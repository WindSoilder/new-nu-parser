//! Constant attributes use native IR calls and values, never expressions.
use super::{RuntimeBindings, definitions::constant};
use crate::{
    compiler::Compiler,
    errors::SourceError,
    id::{AttributeId, NodeId},
    ir_generator::source_error,
    parser::AstNode,
};
use nu_protocol::{
    CustomExample, FromValue, PipelineData, Signature, Value, category_from_string,
    engine::{Call, Stack, StateWorkingSet},
};

type Metadata = (Vec<(String, Value)>, Vec<CustomExample>);
pub(super) fn evaluate(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    working_set: &StateWorkingSet<'_>,
    attributes: AttributeId,
    signature: &mut Signature,
) -> Result<Metadata, SourceError> {
    let mut values = vec![];
    let mut examples = vec![];
    for &node in &compiler.attributes[attributes.get()].nodes {
        let parts = &compiler.get_call(node).parts;
        let words = parts
            .iter()
            .take_while(|p| matches!(compiler.get_node(**p), AstNode::Name))
            .count();
        let (name, head, id) = (1..=words)
            .rev()
            .find_map(|head| {
                let name = parts[..head]
                    .iter()
                    .map(|p| compiler.node_as_str(*p))
                    .collect::<Vec<_>>()
                    .join(" ");
                compiler
                    .find_builtin(format!("attr {name}").as_bytes())
                    .and_then(|id| bindings.builtins.get(&id))
                    .copied()
                    .map(|id| (name, head, id))
            })
            .ok_or_else(|| source_error(node, "Unknown command attribute"))?;
        let command = working_set.get_decl(id);
        if !command.is_const() {
            return Err(source_error(
                node,
                "Command attributes must support constant evaluation",
            ));
        }
        let attr_signature = command.signature();
        let mut stack = Stack::new();
        let mut call = Call::build(id, bindings.span(compiler.get_span(node)));
        let mut i = head;
        while let Some(&arg) = parts.get(i) {
            let span = bindings.span(compiler.get_span(arg));
            let flag = match *compiler.get_node(arg) {
                AstNode::FlagLong(name) => attr_signature.get_long_flag(compiler.node_as_str(name)),
                AstNode::FlagShort(name) => compiler
                    .node_as_str(name)
                    .chars()
                    .next()
                    .and_then(|c| attr_signature.get_short_flag(c)),
                _ => None,
            };
            if let Some(flag) = flag {
                if flag.arg.is_some() {
                    i += 1;
                    let value = parts
                        .get(i)
                        .ok_or_else(|| source_error(arg, "Attribute flag requires a value"))?;
                    call.add_named(
                        &mut stack,
                        &flag.long,
                        "",
                        span,
                        constant(compiler, bindings, *value)?,
                    );
                } else {
                    call.add_flag(&mut stack, &flag.long, "", span);
                }
            } else {
                if matches!(
                    compiler.get_node(arg),
                    AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_)
                ) {
                    return Err(source_error(arg, "Unknown attribute flag"));
                }
                let value = match *compiler.get_node(arg) {
                    AstNode::Closure { block, .. } if name == "example" => {
                        let source = compiler
                            .node_as_str(block)
                            .trim()
                            .strip_prefix('{')
                            .and_then(|s| s.strip_suffix('}'))
                            .unwrap_or(compiler.node_as_str(block))
                            .trim();
                        Value::string(source, span)
                    }
                    _ => constant(compiler, bindings, arg)?,
                };
                call.add_positional(&mut stack, span, value);
            }
            i += 1;
        }
        let call = call.finish();
        let value = command
            .run_const(working_set, &mut stack, &call, PipelineData::empty())
            .and_then(|data| data.into_value(call.head))
            .map_err(|e| source_error(node, e.to_string()))?;
        let convert = |error: nu_protocol::ShellError| source_error(node, error.to_string());
        match name.as_str() {
            "example" => examples.push(CustomExample::from_value(value).map_err(convert)?),
            "search-terms" => signature
                .search_terms
                .extend(Vec::<String>::from_value(value).map_err(convert)?),
            "category" => {
                signature.category =
                    category_from_string(&String::from_value(value).map_err(convert)?)
            }
            "complete" => {
                let name = String::from_value(value).map_err(convert)?;
                let id = super::definitions::command_named(compiler, bindings, &name, node)
                    .ok_or_else(|| {
                        source_error(node, "Unknown command completion attribute target")
                    })?;
                signature.complete = Some(nu_protocol::CommandWideCompleter::Command(id));
            }
            "complete external" => {
                signature.complete = Some(nu_protocol::CommandWideCompleter::External)
            }
            "structured" => {
                return Err(source_error(
                    node,
                    "The structured attribute only applies to externs",
                ));
            }
            _ => values.push((name, value)),
        }
    }
    Ok((values, examples))
}

pub(super) fn example_snippets(compiler: &Compiler) -> std::collections::HashSet<NodeId> {
    compiler
        .attributes
        .iter()
        .flat_map(|attrs| &attrs.nodes)
        .filter_map(|call| {
            let parts = &compiler.get_call(*call).parts;
            (parts
                .first()
                .is_some_and(|node| compiler.node_as_str(*node) == "example"))
            .then_some(parts)
        })
        .flat_map(|parts| {
            parts
                .iter()
                .copied()
                .filter(|node| matches!(compiler.get_node(*node), AstNode::Closure { .. }))
        })
        .collect()
}
