//! Member candidates come only from known values/types, never by evaluating a target.
use super::{
    CompletionAnalysis, CompletionCandidate, CompletionKind, CompletionSession, paths,
    scope::{self, VisibleSymbols},
};
use crate::{compiler::Compiler, id::NodeId, parser::AstNode};
use nu_protocol::{Span, Type, Value};
use std::collections::BTreeMap;

pub(crate) fn fetch(
    analysis: &CompletionAnalysis,
    line: &str,
    session: &CompletionSession,
    visible: &VisibleSymbols,
) -> Vec<CompletionCandidate> {
    let Some(target) = analysis.site.member_target else {
        return Vec::new();
    };
    let (value, ty) = known_target(&analysis.compiler, target, session, visible, 0);
    let mut fields = BTreeMap::new();
    if let Some(value) = value {
        fields_from_value(&value, &mut fields);
    } else {
        fields_from_type(&ty, &mut fields);
    }
    let prefix = paths::decoded_prefix(analysis);
    fields
        .into_iter()
        .filter(|(name, _)| name.starts_with(&prefix))
        .map(|(name, ty)| {
            let mut candidate =
                paths::value_candidate(analysis, line, &name, CompletionKind::Member, true);
            candidate.append_whitespace = false;
            let quoted = analysis.site.node.is_some_and(|node| {
                matches!(
                    analysis.compiler.get_node(node),
                    AstNode::String | AstNode::RawString
                )
            });
            if !quoted
                && (name.is_empty()
                    || name
                        .chars()
                        .any(|ch| !(ch.is_alphabetic() || ch == '_' || ch == '-')))
            {
                candidate.replacement = paths::double_quoted(&name);
            }
            candidate.description = Some(ty.to_string());
            candidate
        })
        .collect()
}

fn known_target(
    compiler: &Compiler,
    node: NodeId,
    session: &CompletionSession,
    visible: &VisibleSymbols,
    depth: usize,
) -> (Option<Value>, Type) {
    if depth > 64 {
        return (None, Type::Any);
    }
    match *compiler.get_node(node) {
        AstNode::Variable => {
            let name = compiler.node_as_str(node).trim_start_matches('$');
            if name == "env" {
                return (
                    Some(Value::record(
                        session
                            .environment
                            .iter()
                            .map(|(name, value)| (name.clone(), value.clone()))
                            .collect(),
                        Span::unknown(),
                    )),
                    Type::Any,
                );
            }
            visible
                .variables
                .get(name)
                .map_or((None, Type::Any), |variable| {
                    (
                        variable.metadata.value.clone(),
                        variable.metadata.ty.clone(),
                    )
                })
        }
        AstNode::MemberAccess { target, field } => {
            let (value, ty) = known_target(compiler, target, session, visible, depth + 1);
            let Some(name) = scope::name_text(compiler, field) else {
                return (None, Type::Any);
            };
            let index = matches!(compiler.get_node(field), AstNode::Int)
                .then(|| name.parse::<usize>().ok())
                .flatten();
            (
                value.and_then(|value| follow_value(value, &name, index)),
                follow_type(&ty, &name, index),
            )
        }
        _ => (
            literal_value(compiler, node, depth + 1),
            scope::inferred_type(compiler, node, depth + 1),
        ),
    }
}

fn follow_value(value: Value, name: &str, index: Option<usize>) -> Option<Value> {
    match value {
        Value::Record { val, .. } if index.is_none() => val.get(name).cloned(),
        Value::List { vals, .. } => {
            if let Some(index) = index {
                vals.get(index).cloned()
            } else {
                Some(Value::list(
                    vals.into_iter()
                        .filter_map(|value| follow_value(value, name, None))
                        .collect(),
                    Span::unknown(),
                ))
            }
        }
        _ => None,
    }
}

fn follow_type(ty: &Type, name: &str, index: Option<usize>) -> Type {
    match ty {
        Type::Record(fields) | Type::Table(fields) if index.is_none() => fields
            .iter()
            .find(|(field, _)| field == name)
            .map_or(Type::Any, |(_, ty)| ty.clone()),
        Type::List(inner) => {
            if index.is_some() {
                (**inner).clone()
            } else {
                follow_type(inner, name, None)
            }
        }
        _ => Type::Any,
    }
}

fn fields_from_type(ty: &Type, fields: &mut BTreeMap<String, Type>) {
    match ty {
        Type::Record(columns) | Type::Table(columns) => fields.extend(columns.iter().cloned()),
        Type::List(inner) => fields_from_type(inner, fields),
        _ => {}
    }
}

fn fields_from_value(value: &Value, fields: &mut BTreeMap<String, Type>) {
    match value {
        Value::Record { val, .. } => fields.extend(
            val.iter()
                .map(|(name, value)| (name.clone(), value.get_type())),
        ),
        Value::List { vals, .. } => {
            for value in vals {
                fields_from_value(value, fields);
            }
        }
        _ => {}
    }
}

/// A literal whitelist for analysis. Calls, closures, interpolation, and other
/// computations are deliberately absent; inspecting a literal runs no code.
pub(crate) fn literal_value(compiler: &Compiler, node: NodeId, depth: usize) -> Option<Value> {
    if depth > 64 {
        return None;
    }
    let span = Span::unknown();
    Some(match *compiler.get_node(node) {
        AstNode::PipeElement { expr, .. } | AstNode::Statement(expr) => {
            return literal_value(compiler, expr, depth + 1);
        }
        AstNode::Block(id) if compiler.blocks[id.get()].nodes.len() == 1 => {
            return literal_value(compiler, compiler.blocks[id.get()].nodes[0], depth + 1);
        }
        AstNode::Int => Value::int(
            crate::ir_generator::literal::integer(compiler.node_as_str(node)).ok()?,
            span,
        ),
        AstNode::Float => Value::float(
            crate::ir_generator::literal::float(compiler.node_as_str(node)).ok()?,
            span,
        ),
        AstNode::Duration | AstNode::Filesize => {
            crate::ir_generator::literal::unit_value(compiler.node_as_str(node), span).ok()?
        }
        AstNode::Datetime => Value::date(
            crate::ir_generator::literal::datetime(compiler.node_as_str(node)).ok()?,
            span,
        ),
        AstNode::Binary => Value::binary(
            crate::ir_generator::literal::binary(compiler.node_as_str(node)).ok()?,
            span,
        ),
        AstNode::CellPath => Value::cell_path(
            crate::ir_generator::literal::cell_path(compiler.node_as_str(node), span).ok()?,
            span,
        ),
        AstNode::String | AstNode::Name => Value::string(
            crate::ir_generator::literal::string(compiler.node_as_str(node)).ok()?,
            span,
        ),
        AstNode::RawString => Value::string(
            crate::ir_generator::literal::raw_string(compiler.node_as_str(node)).ok()?,
            span,
        ),
        AstNode::True => Value::bool(true, span),
        AstNode::False => Value::bool(false, span),
        AstNode::Null => Value::nothing(span),
        AstNode::List(id) => Value::list(
            compiler.lists[id.get()]
                .items
                .iter()
                .map(|&node| literal_value(compiler, node, depth + 1))
                .collect::<Option<_>>()?,
            span,
        ),
        AstNode::Record(id) => Value::record(
            compiler.records[id.get()]
                .pairs
                .iter()
                .map(|&(name, value)| {
                    Some((
                        scope::name_text(compiler, name)?,
                        literal_value(compiler, value, depth + 1)?,
                    ))
                })
                .collect::<Option<_>>()?,
            span,
        ),
        _ => return None,
    })
}
