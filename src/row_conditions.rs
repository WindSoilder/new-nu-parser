//! Signature-selected row predicates. Bind commands first, then normalize all
//! pending predicates as one batch through the local parser and bind once more.
use crate::{
    compiler::{Compiler, Span},
    id::{BuiltinId, NodeId},
    ir_generator::source_error,
    lexer::lex,
    parser::{AstNode, Parser},
    resolver::{CallResolution, Decl, ResolvedArg, ResolvedParam},
};
use std::collections::{HashMap, HashSet};

#[derive(Clone)]
pub(crate) struct RowPlan {
    builtin: BuiltinId,
    head: usize,
    parts: Vec<NodeId>,
    first: usize,
    span: Span,
}

pub(crate) fn plan(c: &Compiler, node: NodeId, resolution: &CallResolution) -> Option<RowPlan> {
    if c.row_targets.contains_key(&node) {
        return None;
    }
    let Decl::Builtin(builtin) = resolution.decl_id else {
        return None;
    };
    let signature = c.builtin_signatures.get(&builtin)?;
    let parameter = signature
        .required_positional
        .iter()
        .position(|p| matches!(p.shape, nu_protocol::SyntaxShape::RowCondition))?;
    let first = resolution.resolved.iter().find_map(|arg| match arg {
        ResolvedArg::RequiedPosParam {
            param: ResolvedParam::Builtin(index),
            value,
        } if *index == parameter => Some(*value),
        _ => None,
    })?;
    let parts = resolution.expanded_parts.as_ref()?;
    let first_index = parts
        .iter()
        .skip(resolution.head_parts)
        .position(|&part| part == first)?
        + resolution.head_parts;
    if first_index + 1 == parts.len() {
        let mut root = first;
        while let AstNode::MemberAccess { target, .. } = *c.get_node(root) {
            root = target;
        }
        if matches!(c.get_node(first), AstNode::Closure { .. })
            || matches!(c.get_node(root), AstNode::Variable)
                && !matches!(c.get_span_contents(root), b"$it" | b"$in")
        {
            return None;
        }
    }
    let call_span = c.get_span(node);
    let mut start = c.get_span(first).start;
    // Recover parentheses retained by the source even when a one-statement
    // subexpression collapsed to its child node in the first parser pass.
    let original = &c.get_call(node).parts;
    let previous = parts
        .get(first_index.wrapping_sub(1))
        .filter(|p| {
            let span = c.get_span(**p);
            call_span.start <= span.start && span.end <= start
        })
        .or_else(|| original.first());
    if let Some(previous) = previous {
        let previous = c.get_span(*previous).end;
        if previous <= start
            && let Some(bytes) = c.source.get(previous..start)
        {
            let mut offset = 0;
            loop {
                while bytes.get(offset).is_some_and(u8::is_ascii_whitespace) {
                    offset += 1;
                }
                if bytes.get(offset) == Some(&b'#') {
                    while bytes.get(offset).is_some_and(|byte| *byte != b'\n') {
                        offset += 1;
                    }
                } else {
                    break;
                }
            }
            if bytes.get(offset) == Some(&b'(') {
                start = previous + offset;
            }
        }
    }
    Some(RowPlan {
        builtin,
        head: resolution.head_parts,
        parts: parts.clone(),
        first: first_index,
        span: Span::new(start, call_span.end),
    })
}

pub(crate) fn normalize(c: &mut Compiler, plans: &HashMap<NodeId, RowPlan>) {
    let mut plans: Vec<_> = plans.iter().collect();
    plans.sort_by_key(|(node, _)| **node);
    for (&node, plan) in plans {
        if c.row_targets.contains_key(&node) {
            c.errors
                .push(source_error(node, "Row predicate was already normalized"));
            continue;
        }
        if plan.span.start > plan.span.end
            || !c
                .file_offsets
                .iter()
                .any(|(_, start, end)| *start <= plan.span.start && plan.span.end <= *end)
        {
            c.errors.push(source_error(
                node,
                "Row predicate crosses unrelated source units",
            ));
            continue;
        }
        let (tokens, error) = lex(&c.source[plan.span.start..plan.span.end], plan.span.start);
        if let Err(error) = error {
            c.errors.push(source_error(
                node,
                format!("Invalid row predicate: {:?}", error.item),
            ));
            continue;
        }
        let previous = c.root;
        let (compiler, closure) =
            Parser::new(std::mem::take(c), tokens).parse_row_condition(plan.span);
        *c = compiler;
        c.root = previous;
        let mut pending: Vec<_> = plan.parts[plan.first..].to_vec();
        let mut seen = HashSet::new();
        while let Some(old) = pending.pop() {
            if seen.insert(old) {
                pending.extend(crate::modules::children(c, old));
            }
        }
        c.discarded_nodes.extend(seen);
        let mut parts = plan.parts[..plan.first].to_vec();
        parts.push(closure);
        let AstNode::Call(id) = *c.get_node(node) else {
            continue;
        };
        c.calls[id.get()].parts = parts;
        c.row_targets.insert(node, (plan.builtin, plan.head));
    }
}
