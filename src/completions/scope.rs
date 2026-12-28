//! Cursor visibility is derived from reachable local nodes. It remains usable
//! when an unfinished signature cannot be passed to the strict resolver.
use super::{CompletionAnalysis, CompletionSession, SessionVariable};
use crate::{compiler::Compiler, id::NodeId, parser::AstNode};
use nu_protocol::Type;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub(crate) struct VisibleVariable {
    pub metadata: SessionVariable,
}

pub(crate) struct VisibleSymbols {
    pub commands: BTreeMap<String, NodeId>,
    pub runtime_commands: BTreeMap<String, nu_protocol::Signature>,
    pub hidden_commands: BTreeSet<String>,
    pub modules: BTreeMap<String, super::modules::ModuleHint>,
    pub overlays: BTreeSet<String>,
    pub active_overlays: BTreeSet<String>,
    pub variables: BTreeMap<String, VisibleVariable>,
}

pub(crate) fn visible(
    analysis: &CompletionAnalysis,
    session: &CompletionSession,
) -> VisibleSymbols {
    visible_in(
        &analysis.compiler,
        &analysis.site.contexts,
        analysis.buffer_span.start + analysis.cursor,
        session,
    )
}

pub(crate) fn visible_in(
    compiler: &Compiler,
    contexts: &[NodeId],
    cursor: usize,
    session: &CompletionSession,
) -> VisibleSymbols {
    let mut result = VisibleSymbols {
        commands: BTreeMap::new(),
        runtime_commands: BTreeMap::new(),
        hidden_commands: BTreeSet::new(),
        modules: BTreeMap::new(),
        overlays: BTreeSet::new(),
        active_overlays: BTreeSet::new(),
        variables: session
            .variables
            .iter()
            .map(|(name, metadata)| {
                (
                    name.clone(),
                    VisibleVariable {
                        metadata: metadata.clone(),
                    },
                )
            })
            .collect(),
    };
    let mut modules = super::modules::cached(session);
    let mut overlays = super::overlays::OverlayHints::new(session);
    if let Some((engine, _)) = &session.runtime {
        result.overlays = engine
            .scope
            .overlays
            .iter()
            .map(|(name, _)| String::from_utf8_lossy(name).into_owned())
            .collect();
        result.active_overlays = engine
            .scope
            .active_overlays
            .iter()
            .map(|id| String::from_utf8_lossy(&engine.scope.overlays[id.get()].0).into_owned())
            .collect();
    }
    for &context in contexts {
        match *compiler.get_node(context) {
            AstNode::Block(block) => {
                for &original in &compiler.blocks[block.get()].nodes {
                    let node = crate::modules::declaration(compiler, original);
                    if compiler.get_span(original).start < cursor {
                        if let AstNode::Module {
                            name,
                            block: Some(body),
                        } = *compiler.get_node(node)
                        {
                            if let Some(name) = name_text(compiler, name) {
                                let hint = super::modules::inline(
                                    compiler,
                                    name.clone(),
                                    body,
                                    &modules,
                                    0,
                                );
                                modules.insert(name, hint);
                            }
                        }
                        if compiler.get_span(original).end <= cursor {
                            super::modules::apply(compiler, node, &mut modules, &mut result);
                            if contexts.iter().any(|context| {
                                matches!(
                                    compiler.get_node(*context),
                                    AstNode::Def { .. } | AstNode::Closure { .. }
                                )
                            }) {
                                overlays.preserve_lexical(&result);
                            }
                            overlays.apply(compiler, node, &modules, &mut result, session);
                        }
                    }
                    match *compiler.get_node(node) {
                        AstNode::Def { name, .. }
                        | AstNode::Extern { name, .. }
                        | AstNode::Alias { new_name: name, .. } => {
                            if let Some(name) = name_text(compiler, name) {
                                result.commands.insert(name, node);
                            }
                        }
                        AstNode::Let {
                            variable_name,
                            ty,
                            initializer,
                            ..
                        }
                        | AstNode::Const {
                            variable_name,
                            ty,
                            initializer,
                        } if compiler.get_span(initializer).end <= cursor
                            && compiler.get_span(node).start < cursor
                            && !contexts.contains(&node) =>
                        {
                            if let Some(name) = name_text(compiler, variable_name) {
                                result.variables.insert(
                                    name.trim_start_matches('$').into(),
                                    VisibleVariable {
                                        metadata: SessionVariable {
                                            ty: ty.map_or_else(
                                                || inferred_type(compiler, initializer, 0),
                                                |ty| declared_type(compiler, ty, 0),
                                            ),
                                            value: super::members::literal_value(
                                                compiler,
                                                initializer,
                                                0,
                                            ),
                                        },
                                    },
                                );
                            }
                        }
                        _ => {}
                    }
                    if compiler.get_span(original).end <= cursor {
                        overlays.record(compiler, node, &result);
                    }
                }
            }
            AstNode::Def { params, block, .. } => add_params(
                compiler,
                params,
                contexts.contains(&block),
                cursor,
                &mut result,
            ),
            AstNode::Closure {
                params: Some(params),
                block,
            } => add_params(
                compiler,
                params,
                contexts.contains(&block),
                cursor,
                &mut result,
            ),
            AstNode::Where { predicate }
                if matches!(compiler.get_node(predicate), AstNode::Variable) =>
            {
                // A still-edited `$i` may become `$it` (a row predicate) or
                // another variable (a closure operand) when completed.
                result.variables.insert(
                    "it".into(),
                    VisibleVariable {
                        metadata: SessionVariable {
                            ty: Type::Any,
                            value: None,
                        },
                    },
                );
            }
            AstNode::RowCondition { block, .. } if contexts.contains(&block) => {
                result.variables.insert(
                    "it".into(),
                    VisibleVariable {
                        metadata: SessionVariable {
                            ty: Type::Any,
                            value: None,
                        },
                    },
                );
            }
            AstNode::For {
                variable, block, ..
            } if contexts.contains(&block) => {
                add_variable(compiler, variable, Type::Any, &mut result)
            }
            AstNode::Match(id) => {
                for &(pattern, body) in &compiler.matches[id.get()].match_arms {
                    if contexts.contains(&body) {
                        add_pattern(compiler, pattern, &mut result);
                    }
                }
            }
            _ => {}
        }
    }
    result.modules = modules;
    result
}

fn add_variable(compiler: &Compiler, name: NodeId, ty: Type, result: &mut VisibleSymbols) {
    if let Some(name) = name_text(compiler, name) {
        result.variables.insert(
            name.trim_start_matches('$').into(),
            VisibleVariable {
                metadata: SessionVariable { ty, value: None },
            },
        );
    }
}

fn add_params(
    compiler: &Compiler,
    params: NodeId,
    body: bool,
    cursor: usize,
    result: &mut VisibleSymbols,
) {
    let AstNode::Params(params) = *compiler.get_node(params) else {
        return;
    };
    for &node in &compiler.params[params.get()].nodes {
        if !body && compiler.get_span(node).end >= cursor {
            continue;
        }
        match *compiler.get_node(node) {
            AstNode::PosParam { name, ty, .. } | AstNode::RestParam { name, ty, .. } => {
                add_variable(
                    compiler,
                    name,
                    ty.map_or(Type::Any, |ty| declared_type(compiler, ty, 0)),
                    result,
                )
            }
            AstNode::FlagParam { long, ty, .. } => {
                if let AstNode::FlagLong(name) = *compiler.get_node(long) {
                    add_variable(
                        compiler,
                        name,
                        ty.map_or(Type::Any, |ty| declared_type(compiler, ty, 0)),
                        result,
                    );
                }
            }
            AstNode::SwitchFlagParam { long, .. } => {
                if let AstNode::FlagLong(name) = *compiler.get_node(long) {
                    add_variable(compiler, name, Type::Bool, result);
                }
            }
            _ => {}
        }
    }
}

fn add_pattern(compiler: &Compiler, node: NodeId, result: &mut VisibleSymbols) {
    match *compiler.get_node(node) {
        AstNode::Variable => add_variable(compiler, node, Type::Any, result),
        AstNode::List(id) => {
            for &item in &compiler.lists[id.get()].items {
                add_pattern(compiler, item, result);
            }
        }
        AstNode::Record(id) => {
            for &(_, value) in &compiler.records[id.get()].pairs {
                add_pattern(compiler, value, result);
            }
        }
        _ => {}
    }
}

pub(crate) fn name_text(compiler: &Compiler, node: NodeId) -> Option<String> {
    if matches!(compiler.get_node(node), AstNode::Garbage | AstNode::Comment) {
        return None;
    }
    let source = std::str::from_utf8(compiler.get_span_contents(node)).ok()?;
    let name = crate::ir_generator::literal::string(source).unwrap_or_else(|_| source.to_owned());
    (!name.is_empty()).then_some(name)
}

pub(crate) fn declared_type(compiler: &Compiler, node: NodeId, depth: usize) -> Type {
    if depth > 64 {
        return Type::Any;
    }
    match *compiler.get_node(node) {
        AstNode::Type { name, args, .. } => match compiler.node_as_str(name) {
            "int" => Type::Int,
            "float" => Type::Float,
            "number" => Type::Number,
            "bool" => Type::Bool,
            "string" | "path" | "directory" => Type::String,
            "cell-path" => Type::CellPath,
            "list" => {
                let inner = args
                    .and_then(|n| match compiler.get_node(n) {
                        AstNode::TypeArgs(id) => compiler.type_args[id.get()].args.first().copied(),
                        _ => None,
                    })
                    .map_or(Type::Any, |n| declared_type(compiler, n, depth + 1));
                Type::List(Box::new(inner))
            }
            _ => Type::Any,
        },
        AstNode::RecordType { fields, .. } | AstNode::TableType { fields, .. } => {
            let AstNode::Params(id) = *compiler.get_node(fields) else {
                return Type::Any;
            };
            let fields = compiler.params[id.get()]
                .nodes
                .iter()
                .filter_map(|&field| {
                    if let AstNode::PosParam { name, ty, .. } = *compiler.get_node(field) {
                        Some((
                            name_text(compiler, name)?,
                            ty.map_or(Type::Any, |ty| declared_type(compiler, ty, depth + 1)),
                        ))
                    } else {
                        None
                    }
                })
                .collect();
            if matches!(compiler.get_node(node), AstNode::RecordType { .. }) {
                Type::Record(fields)
            } else {
                Type::Table(fields)
            }
        }
        _ => Type::Any,
    }
}

pub(crate) fn inferred_type(compiler: &Compiler, node: NodeId, depth: usize) -> Type {
    if depth > 64 {
        return Type::Any;
    }
    if let Some(types) = &compiler.type_info
        && let Some(&ty) = types.node_types.get(node.get())
    {
        return crate::runtime::runtime_type(compiler, types, ty);
    }
    match *compiler.get_node(node) {
        AstNode::PipeElement { expr, .. } | AstNode::Statement(expr) => {
            inferred_type(compiler, expr, depth + 1)
        }
        AstNode::Block(id) if compiler.blocks[id.get()].nodes.len() == 1 => {
            inferred_type(compiler, compiler.blocks[id.get()].nodes[0], depth + 1)
        }
        AstNode::Int => Type::Int,
        AstNode::Float => Type::Float,
        AstNode::True | AstNode::False => Type::Bool,
        AstNode::String | AstNode::RawString | AstNode::Name | AstNode::StringInterp(_) => {
            Type::String
        }
        AstNode::Record(id) => Type::Record(
            compiler.records[id.get()]
                .pairs
                .iter()
                .filter_map(|&(key, value)| {
                    Some((
                        name_text(compiler, key)?,
                        inferred_type(compiler, value, depth + 1),
                    ))
                })
                .collect(),
        ),
        AstNode::Table(id) => {
            let table = &compiler.tables[id.get()];
            let AstNode::List(header) = *compiler.get_node(table.header) else {
                return Type::Any;
            };
            Type::Table(
                compiler.lists[header.get()]
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(|(index, &name)| {
                        Some((
                            name_text(compiler, name)?,
                            table
                                .cols
                                .get(index)
                                .and_then(|column| column.first())
                                .map_or(Type::Any, |&node| {
                                    inferred_type(compiler, node, depth + 1)
                                }),
                        ))
                    })
                    .collect(),
            )
        }
        AstNode::List(id) => Type::List(Box::new(
            compiler.lists[id.get()]
                .items
                .first()
                .map_or(Type::Any, |&n| inferred_type(compiler, n, depth + 1)),
        )),
        _ => Type::Any,
    }
}
