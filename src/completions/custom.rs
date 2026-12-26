//! Invoke only an explicitly selected completer through the existing IR engine.
use super::{
    CompletionAnalysis, CompletionCandidate, CompletionKind, CompletionReference,
    CompletionSession, ProviderOutcome,
    metadata::ArgumentMetadata,
    paths,
    scope::{self, VisibleSymbols},
};
use crate::parser::AstNode;
use nu_protocol::{PipelineData, Record, Span, Value, engine::Call};

pub(crate) fn fetch(
    analysis: &CompletionAnalysis,
    line: &str,
    session: &CompletionSession,
    visible: &VisibleSymbols,
    metadata: &ArgumentMetadata,
) -> Result<ProviderOutcome, String> {
    let Some(reference) = &metadata.reference else {
        return Ok(ProviderOutcome::Decline);
    };
    let id = match reference {
        CompletionReference::Runtime(id) => *id,
        CompletionReference::Local(node) => {
            let name = scope::name_text(&analysis.compiler, *node)
                .ok_or("Invalid completion command name")?;
            if let Some(&declaration) = visible.commands.get(&name) {
                // An unsubmitted pure literal result can be inspected safely.
                // Never compile/evaluate the unfinished buffer or a target call.
                if let AstNode::Def { block, .. } = *analysis.compiler.get_node(declaration)
                    && let Some(value) = super::members::literal_value(&analysis.compiler, block, 0)
                {
                    return read_output(value, analysis, line);
                }
                return Err(format!(
                    "Submit completion command `{name}` before invoking its body"
                ));
            }
            session
                .commands
                .get(&name)
                .and_then(|command| command.declaration)
                .ok_or_else(|| format!("Completion command `{name}` is not registered"))?
        }
    };
    let (engine, stack) = session
        .runtime
        .as_ref()
        .ok_or("Custom completion requires a runtime session snapshot")?;
    if id.get() >= engine.num_decls() {
        return Err("Completion command is not registered in this runtime snapshot".into());
    }
    let command = engine.get_decl(id);
    if command
        .attributes()
        .iter()
        .any(|(name, _)| name == "interactive")
    {
        return Err("Interactive completers require terminal ownership from the host".into());
    }
    if let Some(block) = command.block_id()
        && (block.get() >= engine.num_blocks() || engine.get_block(block).ir_block.is_none())
    {
        return Err("Completion command has no executable IR".into());
    }
    let signature = command.signature();
    let mut stack = (**stack).clone();
    let span = Span::unknown();
    let mut call = Call::build(id, span);
    for (index, parameter) in signature
        .required_positional
        .iter()
        .chain(&signature.optional_positional)
        .enumerate()
    {
        let value = match parameter.name.as_str() {
            "buffer" => Value::string(line, span),
            "token" => token_value(analysis),
            "place" => place_value(analysis, metadata),
            _ if index == 0 => Value::string(line, span),
            _ if index == 1 => Value::int(analysis.cursor as i64, span),
            _ if index >= signature.required_positional.len() => break,
            _ => Value::nothing(span),
        };
        call.add_positional(&mut stack, span, value);
    }
    let value = nu_engine::eval_ir_call(engine, &mut stack, call, PipelineData::empty())
        .and_then(|output| output.into_value(span))
        .map_err(|error| error.to_string())?;
    read_output(value, analysis, line)
}

fn range_value(start: usize, end: usize) -> Value {
    let span = Span::unknown();
    Value::record(
        [
            (String::from("start"), Value::int(start as i64, span)),
            (String::from("end"), Value::int(end as i64, span)),
        ]
        .into_iter()
        .collect(),
        span,
    )
}

fn token_value(analysis: &CompletionAnalysis) -> Value {
    let span = Span::unknown();
    let mut record = Record::new();
    record.insert("text", Value::string(&analysis.site.prefix, span));
    record.insert("kind", Value::string("value", span));
    record.insert(
        "span",
        range_value(
            analysis.site.replacement.start,
            analysis.site.replacement.end,
        ),
    );
    Value::record(record, span)
}

fn place_value(analysis: &CompletionAnalysis, metadata: &ArgumentMetadata) -> Value {
    let span = Span::unknown();
    let mut record = Record::new();
    record.insert("cursor", Value::int(analysis.cursor as i64, span));
    record.insert(
        "target",
        range_value(
            analysis.site.replacement.start,
            analysis.site.replacement.end,
        ),
    );
    record.insert("shape", Value::string(metadata.shape.to_string(), span));
    record.insert(
        "kind",
        Value::string(
            if analysis.site.preceding_flag.is_some() {
                "flag-value"
            } else {
                "positional"
            },
            span,
        ),
    );
    if let Some(index) = analysis.site.part_index {
        record.insert("call_part_index", Value::int(index as i64, span));
    }
    match &metadata.parameter {
        super::metadata::ParameterKey::Positional(index) => {
            record.insert("index", Value::int(*index as i64, span));
        }
        super::metadata::ParameterKey::Flag(name) => {
            record.insert("flag", Value::string(name, span));
        }
    }
    let mut words = analysis
        .site
        .enclosing_call
        .map(|node| {
            analysis
                .compiler
                .get_call(node)
                .parts
                .iter()
                .map(|&node| {
                    Value::string(
                        String::from_utf8_lossy(analysis.compiler.get_span_contents(node)),
                        span,
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if analysis.site.node.is_none() || words.is_empty() {
        words.push(Value::string("", span));
    }
    record.insert("command", Value::list(words, span));
    Value::record(record, span)
}

fn read_output(
    value: Value,
    analysis: &CompletionAnalysis,
    line: &str,
) -> Result<ProviderOutcome, String> {
    let values = match value {
        Value::Nothing { .. } => return Ok(ProviderOutcome::Decline),
        Value::List { vals, .. } => vals,
        Value::Record { val, .. } => match val.get("completions") {
            Some(Value::List { vals, .. }) => vals.clone(),
            Some(Value::Nothing { .. }) => return Ok(ProviderOutcome::Decline),
            _ => {
                return Err(
                    "Custom completer must return a list, nothing, or {completions: list}".into(),
                );
            }
        },
        _ => return Err("Custom completer must return a list or nothing".into()),
    };
    let prefix = paths::decoded_prefix(analysis);
    let mut candidates = Vec::new();
    for value in values {
        let (text, description, range, append) = match value {
            Value::String { val, .. } => (val, None, None, None),
            Value::Record { val, .. } => {
                let Some(text) = val.get("value").and_then(|value| value.as_str().ok()) else {
                    continue;
                };
                let description = val
                    .get("description")
                    .and_then(|value| value.as_str().ok())
                    .map(str::to_owned);
                let append = val
                    .get("append_whitespace")
                    .and_then(|value| value.as_bool().ok());
                let range = val
                    .get("span")
                    .and_then(|value| value.as_record().ok())
                    .and_then(|record| {
                        Some(
                            usize::try_from(record.get("start")?.as_int().ok()?).ok()?
                                ..usize::try_from(record.get("end")?.as_int().ok()?).ok()?,
                        )
                    });
                (text.to_owned(), description, range, append)
            }
            _ => continue,
        };
        if !text.starts_with(&prefix) {
            continue;
        }
        let mut candidate: CompletionCandidate = paths::value_candidate(
            analysis,
            line,
            &text,
            CompletionKind::Value,
            append.unwrap_or(true),
        );
        if analysis.site.kind == super::SiteKind::Flag {
            candidate.replacement = text;
            candidate.kind = CompletionKind::Flag;
        }
        candidate.description = description;
        if let Some(range) = range {
            if range.start > range.end
                || range.end > line.len()
                || !line.is_char_boundary(range.start)
                || !line.is_char_boundary(range.end)
            {
                continue;
            }
            candidate.range = range;
        }
        candidates.push(candidate);
    }
    Ok(ProviderOutcome::Answer(candidates))
}
