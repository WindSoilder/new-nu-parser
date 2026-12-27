//! A small proof for local commands returning already-collected values.
//!
//! Return types do not guarantee materialization. Accept only single-expression
//! bodies built from literals, actual parameters and pure value operations,
//! without calls, input forwarding, metadata or process-exit provenance.

use super::RuntimeBindings;
use crate::{compiler::Compiler, id::NodeId, parser::AstNode};
use nu_protocol::{DeclId, Signature, VarId, engine::StateWorkingSet};
use std::collections::HashSet;

pub(super) fn register(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &StateWorkingSet<'_>,
) {
    for (index, &node) in compiler.decl_nodes.iter().enumerate() {
        let AstNode::Def { block, .. } = *compiler.get_node(node) else {
            continue;
        };
        let local = DeclId::new(index);
        let Some(&runtime) = bindings.declarations.get(&local) else {
            continue;
        };
        let Some(&block_id) = bindings.blocks.get(&node) else {
            continue;
        };
        let signature = &working_set.get_block(block_id).signature;
        if is_value_expression(compiler, bindings, block, signature) {
            bindings.materialized_declarations.insert(runtime);
        }
    }
}

fn is_value_expression(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    body: NodeId,
    signature: &Signature,
) -> bool {
    let parameters: HashSet<VarId> = signature
        .required_positional
        .iter()
        .chain(&signature.optional_positional)
        .chain(&signature.rest_positional)
        .filter_map(|arg| arg.var_id)
        .chain(signature.named.iter().filter_map(|flag| flag.var_id))
        .collect();
    let mut pending = vec![body];
    // Parsed syntax is a tree here. A bound also keeps malformed/reused syntax
    // conservative without recursion or unchecked cycle assumptions.
    let mut remaining = compiler.ast_nodes.len();
    while let Some(node) = pending.pop() {
        let Some(next) = remaining.checked_sub(1) else {
            return false;
        };
        remaining = next;
        match compiler.get_node(node) {
            AstNode::Block(id) => {
                let [expression] = compiler.blocks[id.get()].nodes.as_slice() else {
                    return false;
                };
                pending.push(*expression);
            }
            AstNode::PipeElement {
                expr,
                redirection: None,
            } => pending.push(*expr),
            AstNode::Int
            | AstNode::Float
            | AstNode::Duration
            | AstNode::Filesize
            | AstNode::Datetime
            | AstNode::Binary
            | AstNode::String
            | AstNode::RawString
            | AstNode::Name
            | AstNode::True
            | AstNode::False
            | AstNode::Null => {}
            AstNode::Variable => {
                if !compiler
                    .var_resolution
                    .get(&node)
                    .and_then(|local| bindings.variables.get(local))
                    .is_some_and(|runtime| parameters.contains(runtime))
                {
                    return false;
                }
            }
            AstNode::Not(operand) => pending.push(*operand),
            AstNode::BinaryOp { lhs, op, rhs } => {
                if !matches!(
                    compiler.get_node(*op),
                    AstNode::Pow
                        | AstNode::Multiply
                        | AstNode::Divide
                        | AstNode::FloorDiv
                        | AstNode::Modulo
                        | AstNode::Plus
                        | AstNode::Minus
                        | AstNode::Append
                        | AstNode::Equal
                        | AstNode::NotEqual
                        | AstNode::LessThan
                        | AstNode::LessThanOrEqual
                        | AstNode::GreaterThan
                        | AstNode::GreaterThanOrEqual
                        | AstNode::RegexMatch
                        | AstNode::NotRegexMatch
                        | AstNode::In
                        | AstNode::NotIn
                        | AstNode::Has
                        | AstNode::NotHas
                        | AstNode::StartsWith
                        | AstNode::NotStartsWith
                        | AstNode::EndsWith
                        | AstNode::NotEndsWith
                        | AstNode::OlderThan
                        | AstNode::NewerThan
                        | AstNode::And
                        | AstNode::Or
                        | AstNode::Xor
                ) {
                    return false;
                }
                pending.extend([*lhs, *rhs]);
            }
            _ => return false,
        }
    }
    true
}
