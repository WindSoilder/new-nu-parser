//! Constant attributes use native IR calls and values, never expressions.
use super::RuntimeBindings;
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
    working_set: &mut StateWorkingSet<'_>,
    attributes: AttributeId,
    signature: &mut Signature,
) -> Result<Metadata, SourceError> {
    let mut values = vec![];
    let mut examples = vec![];
    for &node in &compiler.attributes[attributes.get()].nodes {
        let name = compiler
            .attribute_names
            .get(&node)
            .cloned()
            .ok_or_else(|| source_error(node, "Unknown command attribute"))?;
        let resolution = compiler
            .call_resolution
            .get(&node)
            .ok_or_else(|| source_error(node, "Attribute command was not resolved"))?;
        let crate::resolver::Decl::Builtin(builtin) = resolution.decl_id else {
            return Err(source_error(
                node,
                "Command attributes must support constant evaluation",
            ));
        };
        if resolution.external {
            return Err(source_error(node, "External commands cannot be attributes"));
        }
        let id =
            bindings.builtins.get(&builtin).copied().ok_or_else(|| {
                source_error(node, "Attribute command has no runtime registration")
            })?;
        if !working_set.get_decl(id).is_const() {
            return Err(source_error(
                node,
                "Command attributes must support constant evaluation",
            ));
        }
        let mut arguments = Vec::new();
        for argument in &resolution.ordered {
            use crate::resolver::OrderedArg;
            use nu_protocol::engine::Argument;
            let span = |node| bindings.span(compiler.get_span(node));
            match argument {
                OrderedArg::Positional { value, .. } => {
                    let value = match *compiler.get_node(*value) {
                        AstNode::Closure { block, .. } if name == "example" => {
                            let text = compiler.node_as_str(block).trim();
                            let text = text
                                .strip_prefix('{')
                                .and_then(|s| s.strip_suffix('}'))
                                .unwrap_or(text)
                                .trim();
                            Value::string(text, span(*value))
                        }
                        _ => super::constants::evaluate(compiler, bindings, working_set, *value)?,
                    };
                    arguments.push(Argument::Positional {
                        span: value.span(),
                        val: value,
                    });
                }
                OrderedArg::Spread { value, .. } => arguments.push(Argument::Spread {
                    span: span(*value),
                    vals: super::constants::evaluate(compiler, bindings, working_set, *value)?,
                }),
                OrderedArg::Named {
                    source,
                    name,
                    short,
                    value,
                    attached,
                    ..
                } => {
                    let short = short.map(|c| c.to_string()).unwrap_or_default();
                    let (data, name, short) =
                        nu_protocol::engine::named_flags::data_from_name_and_short(name, &short);
                    arguments.push(if let Some(value) = value {
                        Argument::Named {
                            data,
                            name,
                            short,
                            span: span(*source),
                            val: super::constants::evaluate(
                                compiler,
                                bindings,
                                working_set,
                                *value,
                            )?,
                            attached: *attached,
                        }
                    } else {
                        Argument::Flag {
                            data,
                            name,
                            short,
                            span: span(*source),
                        }
                    });
                }
            }
        }
        let arguments = nu_protocol::engine::named_flags::normalize_engine_arguments(
            &working_set.get_decl(id).signature(),
            arguments,
        )
        .map_err(|e| source_error(node, e.to_string()))?;
        let mut stack = Stack::new();
        let mut call = Call::build(id, bindings.span(compiler.get_span(node)));
        for argument in arguments {
            call.add_argument(&mut stack, argument);
        }
        let call = call.finish();
        let value = working_set
            .get_decl(id)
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
    let roots: Vec<_> = compiler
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
        .collect();
    let mut nodes = std::collections::HashSet::new();
    let mut pending = roots;
    while let Some(node) = pending.pop() {
        if nodes.insert(node) {
            pending.extend(crate::modules::children(compiler, node));
        }
    }
    nodes
}
