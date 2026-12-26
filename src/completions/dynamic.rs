//! Invoke a plugin's completion callback using metadata from the local editing AST.
//!
//! The upstream completion protocol carries an `ast::Call`. It is only a wire
//! description here: literal arguments are copied, other expressions are marked
//! unknown, and no argument or editing-buffer code is evaluated.
use super::{
    CompletionAnalysis, CompletionKind, CompletionSession, ProviderOutcome,
    metadata::{self, ArgumentMetadata, ParameterKey, ResolvedCommand},
    paths,
    scope::VisibleSymbols,
};
use crate::{compiler::Compiler, id::NodeId, parser::AstNode};
use nu_protocol::{
    DynamicCompletionCallRef, Span, Spanned, SuggestionKind, Type, Value,
    ast::{Argument, Call, Expr, Expression, ListItem, RecordItem},
    engine::{ArgType, StateWorkingSet},
};

pub(crate) fn fetch(
    analysis: &CompletionAnalysis,
    line: &str,
    session: &CompletionSession,
    visible: &VisibleSymbols,
    command: &ResolvedCommand,
    metadata: &ArgumentMetadata,
) -> Result<ProviderOutcome, String> {
    let Some((engine, stack)) = &session.runtime else {
        return Ok(ProviderOutcome::Decline);
    };
    if visible
        .commands
        .get(&command.signature.name)
        .is_some_and(|node| {
            matches!(
                analysis.compiler.get_node(*node),
                AstNode::Def { .. } | AstNode::Extern { .. }
            )
        })
    {
        return Ok(ProviderOutcome::Decline);
    }
    let Some(id) = session
        .commands
        .get(&command.signature.name)
        .and_then(|command| command.declaration)
    else {
        return Ok(ProviderOutcome::Decline);
    };
    if id.get() >= engine.num_decls() || !engine.get_decl(id).is_plugin() {
        return Ok(ProviderOutcome::Decline);
    }
    let Some(local_call) = analysis.site.enclosing_call else {
        return Ok(ProviderOutcome::Decline);
    };
    let local_call = analysis.compiler.get_call(local_call);
    let Some(first) = local_call.parts.first().copied() else {
        return Ok(ProviderOutcome::Decline);
    };
    let Some(last) = local_call
        .parts
        .get(command.head_parts.saturating_sub(1))
        .copied()
    else {
        return Ok(ProviderOutcome::Decline);
    };

    // Span callbacks must see the editing source, but its arena must never be
    // merged into the submitted engine. Plugin handles remain shared, just as
    // in the normal completion session snapshot.
    let mut engine = (**engine).clone();
    let source = {
        let mut working_set = StateWorkingSet::new(&engine);
        let file = working_set.add_file("<plugin-completion>", &analysis.compiler.source);
        let source = working_set.get_span_for_file(file);
        engine
            .merge_delta(working_set.render())
            .map_err(|error| error.to_string())?;
        source
    };
    let map_span = |node: NodeId| {
        let span = analysis.compiler.get_span(node);
        Span::new(source.start + span.start, source.start + span.end)
    };
    let mut call = Call::new(Span::new(map_span(first).start, map_span(last).end));
    call.decl_id = id;
    let synthetic_span = call.head.past();
    let invocation = analysis.compiler.get_span(
        analysis
            .site
            .enclosing_call
            .expect("checked enclosing call"),
    );
    let argument_span = |node: NodeId| {
        let span = analysis.compiler.get_span(node);
        if invocation.start <= span.start && span.end <= invocation.end {
            map_span(node)
        } else {
            // Fixed alias arguments belong to the alias definition's source.
            // Keep their values, but anchor their synthetic spans at the
            // invocation so a plugin's whole-call edit cannot erase that
            // preceding definition.
            synthetic_span
        }
    };
    let parts: Vec<_> = command
        .prefix_args
        .iter()
        .chain(local_call.parts[command.head_parts..].iter())
        .copied()
        .collect();
    let mut pending = None;
    for node in parts {
        if let Some(index) = pending.take()
            && !matches!(
                analysis.compiler.get_node(node),
                AstNode::NamedValue { .. }
                    | AstNode::FlagLong(_)
                    | AstNode::FlagShort(_)
                    | AstNode::FlagShortGroup(_)
            )
        {
            if let Argument::Named((_, _, value)) = &mut call.arguments[index] {
                *value = Some(expression(&analysis.compiler, node, argument_span(node)));
            }
            continue;
        }
        let (flag_node, attached) = match *analysis.compiler.get_node(node) {
            AstNode::NamedValue { name, value } => (Some(name), Some(value)),
            AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_) => {
                (Some(node), None)
            }
            AstNode::Spread(value) => {
                call.add_spread(expression(&analysis.compiler, value, argument_span(value)));
                continue;
            }
            _ => (None, None),
        };
        if let Some(flag_node) = flag_node {
            let flags = metadata::flags_for_node(&analysis.compiler, flag_node, &command.signature);
            if flags.is_empty() {
                call.add_unknown(Expression::new_unknown(
                    Expr::Garbage,
                    argument_span(node),
                    Type::Any,
                ));
                continue;
            }
            let flags_len = flags.len();
            for (index, flag) in flags.into_iter().enumerate() {
                let flag_span = argument_span(flag_node);
                let is_short =
                    !matches!(analysis.compiler.get_node(flag_node), AstNode::FlagLong(_));
                let short = is_short.then(|| Spanned {
                    item: flag
                        .short
                        .map(|short| short.to_string())
                        .unwrap_or_default(),
                    span: flag_span,
                });
                let value = if index + 1 == flags_len {
                    attached.map(|node| expression(&analysis.compiler, node, argument_span(node)))
                } else {
                    None
                };
                let expects_value = flag.arg.is_some() && value.is_none();
                call.add_named((
                    Spanned {
                        item: flag.long,
                        span: flag_span,
                    },
                    short,
                    value,
                ));
                if expects_value {
                    pending = Some(call.arguments.len() - 1);
                }
            }
        } else {
            call.add_positional(expression(&analysis.compiler, node, argument_span(node)));
        }
    }

    let pos = source.start + analysis.buffer_span.start + analysis.cursor;
    // An empty trailing slot is still a real completion argument. In
    // particular this extends call.span() through the cursor for plugins that
    // intentionally replace the complete invocation.
    if analysis.site.node.is_none() {
        let slot =
            Expression::new_unknown(Expr::String(String::new()), Span::point(pos), Type::String);
        if let Some(index) = pending {
            if let Argument::Named((_, _, value)) = &mut call.arguments[index] {
                *value = Some(slot);
            }
        } else {
            call.add_positional(slot);
        }
    }
    let arg_type = match &metadata.parameter {
        ParameterKey::Flag(name) => ArgType::Flag(name.as_str().into()),
        ParameterKey::Positional(index) => ArgType::Positional(*index),
    };
    let mut stack = (**stack).clone();
    #[expect(
        deprecated,
        reason = "Nushell's plugin completion protocol requires this marker"
    )]
    let result = engine.get_decl(id).get_dynamic_completion(
        &engine,
        &mut stack,
        DynamicCompletionCallRef {
            call: &call,
            strip: false,
            pos,
        },
        &arg_type,
        nu_protocol::engine::ExperimentalMarker,
    );
    let Some(suggestions) = result.map_err(|error| error.to_string())? else {
        return Ok(ProviderOutcome::Decline);
    };
    let buffer_start = source.start + analysis.buffer_span.start;
    let prefix = paths::decoded_prefix(analysis);
    let candidates = suggestions
        .into_iter()
        .filter(|suggestion| suggestion.value.starts_with(&prefix))
        .filter_map(|suggestion| {
            let kind = match suggestion.kind {
                Some(SuggestionKind::Command(..)) => CompletionKind::Command,
                Some(SuggestionKind::Directory) => CompletionKind::Directory,
                Some(SuggestionKind::File) => CompletionKind::File,
                Some(SuggestionKind::Flag) => CompletionKind::Flag,
                Some(SuggestionKind::Variable) => CompletionKind::Variable,
                _ => CompletionKind::Value,
            };
            let mut candidate = paths::value_candidate(
                analysis,
                line,
                &suggestion.value,
                kind,
                suggestion.append_whitespace,
            );
            if let Some(span) = suggestion.span {
                let start = span.start.checked_sub(buffer_start)?;
                let end = span.end.checked_sub(buffer_start)?;
                if start > end
                    || end > line.len()
                    || !line.is_char_boundary(start)
                    || !line.is_char_boundary(end)
                {
                    return None;
                }
                if (start..end) != candidate.range {
                    // An explicit wider edit may replace the whole invocation;
                    // preserve that replacement as authored by the plugin.
                    candidate.range = start..end;
                    candidate.replacement = suggestion.value;
                    candidate.append_whitespace = suggestion.append_whitespace && end == line.len();
                }
            }
            candidate.description = suggestion.description;
            Some(candidate)
        })
        .collect();
    Ok(ProviderOutcome::Answer(candidates))
}

fn expression(compiler: &Compiler, node: NodeId, span: Span) -> Expression {
    let value = super::members::literal_value(compiler, node, 0);
    let (expr, ty) = value.map_or((Expr::Garbage, Type::Any), |value| {
        let ty = value.get_type();
        (literal_expression(value), ty)
    });
    Expression::new_unknown(expr, span, ty)
}

fn literal_expression(value: Value) -> Expr {
    match value {
        Value::Bool { val, .. } => Expr::Bool(val),
        Value::Int { val, .. } => Expr::Int(val),
        Value::Float { val, .. } => Expr::Float(val),
        Value::String { val, .. } => Expr::String(val),
        Value::Nothing { .. } => Expr::Nothing,
        Value::List { vals, .. } => Expr::List(
            vals.into_iter()
                .map(|value| {
                    let ty = value.get_type();
                    ListItem::Item(Expression::new_unknown(
                        literal_expression(value),
                        Span::unknown(),
                        ty,
                    ))
                })
                .collect(),
        ),
        Value::Record { val, .. } => Expr::Record(
            val.into_owned()
                .into_iter()
                .map(|(name, value)| {
                    let ty = value.get_type();
                    RecordItem::Pair(
                        Expression::new_unknown(Expr::String(name), Span::unknown(), Type::String),
                        Expression::new_unknown(literal_expression(value), Span::unknown(), ty),
                    )
                })
                .collect(),
        ),
        _ => Expr::Garbage,
    }
}
