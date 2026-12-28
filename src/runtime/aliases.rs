//! Persist alias prefixes as native value adapters over locally emitted argument IR.
use super::RuntimeBindings;
use crate::{
    compiler::Compiler,
    errors::SourceError,
    id::DeclId,
    ir_generator::{IrGenerator, source_error},
    parser::AstNode,
    resolver::{Decl, OrderedArg},
};
use nu_protocol::{
    BlockId, PipelineData, PipelineExecutionData, ShellError, Signature,
    ast::Block,
    engine::{Argument, Call, Command, CommandType, EngineState, Stack, StateWorkingSet},
};
use std::{borrow::Cow, sync::Arc};
#[derive(Clone)]
enum Prefix {
    Pos(usize),
    Spread(usize),
    Named(String, Option<char>, Option<usize>),
}
#[derive(Clone)]
struct LocalAlias {
    signature: Signature,
    target: nu_protocol::DeclId,
    prefix: Vec<Prefix>,
    values: BlockId,
    needs_input: bool,
    span: nu_protocol::Span,
    redirections: (Option<nu_protocol::OutDest>, Option<nu_protocol::OutDest>),
}
impl Command for LocalAlias {
    fn name(&self) -> &str {
        &self.signature.name
    }
    fn signature(&self) -> Signature {
        self.signature.clone()
    }
    fn description(&self) -> &str {
        "Locally compiled alias"
    }
    fn decl_span(&self) -> Option<nu_protocol::Span> {
        Some(self.span)
    }
    fn pipe_redirection(&self) -> (Option<nu_protocol::OutDest>, Option<nu_protocol::OutDest>) {
        self.redirections.clone()
    }
    fn command_type(&self) -> CommandType {
        CommandType::Alias
    }
    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run_with_exit_status(engine, stack, call, input)
            .map(|o| o.body)
    }
    fn run_with_exit_status(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineExecutionData, ShellError> {
        let extra = call.arguments(stack).to_vec();
        let (input, prefix_input) = if self.needs_input {
            let value = input.into_value(call.head)?;
            (
                value.clone().into_pipeline_data(),
                value.into_pipeline_data(),
            )
        } else {
            (input, PipelineData::empty())
        };
        let evaluated = super::evaluate_block(engine, stack, self.values, prefix_input)?;
        let values = evaluated.body.into_value(call.head)?.into_list()?;
        nu_protocol::process::check_exit_status_future(evaluated.exit)?;
        let mut builder = Call::build(self.target, call.head);
        for prefix in &self.prefix {
            match prefix {
                Prefix::Pos(index) => {
                    builder.add_positional(stack, call.head, values[*index].clone());
                }
                Prefix::Spread(index) => {
                    builder.add_spread(stack, call.head, values[*index].clone());
                }
                Prefix::Named(name, short, index) => {
                    let short = short.map(|c| c.to_string()).unwrap_or_default();
                    if let Some(index) = index {
                        builder.add_named(stack, name, &short, call.head, values[*index].clone());
                    } else {
                        builder.add_flag(stack, name, &short, call.head);
                    }
                }
            }
        }
        for arg in extra {
            builder.add_argument(stack, arg);
        }
        let target = engine.get_decl(self.target);
        let nested = builder.finish();
        let result = if let Some(id) = target.block_id() {
            let block = engine.get_block(id);
            let mut eval = nu_engine::CallEval::new(
                stack.clone(),
                call.head,
                call.head,
                nu_engine::get_eval_block_with_early_return(engine),
            );
            let result = (|| {
                for arg in nested.arguments(stack).to_vec() {
                    match arg {
                        Argument::Positional { val, .. } => {
                            eval.add_positional(&block.signature, Cow::Owned(val))?
                        }
                        Argument::Spread { vals, span } => {
                            eval.add_spread(&block.signature, vals, span)?
                        }
                        Argument::Flag {
                            data, name, short, ..
                        } => eval.add_named(
                            &block.signature,
                            &String::from_utf8_lossy(&data[name]),
                            Some(String::from_utf8_lossy(&data[short]).into_owned()),
                            None,
                        )?,
                        Argument::Named {
                            data,
                            name,
                            short,
                            val,
                            ..
                        } => eval.add_named(
                            &block.signature,
                            &String::from_utf8_lossy(&data[name]),
                            Some(String::from_utf8_lossy(&data[short]).into_owned()),
                            Some(Cow::Owned(val)),
                        )?,
                        Argument::ParserInfo { .. } => &mut eval,
                    };
                }
                let result = eval.run(engine, block, input);
                if block.redirect_env {
                    eval.redirect_env(engine, stack);
                }
                result
            })();
            result
        } else {
            target.run_with_exit_status(engine, stack, &nested, input)
        };
        nested.leave(stack);
        result
    }
}
pub(super) fn allocate(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
) {
    for (index, &node) in compiler.decl_nodes.iter().enumerate() {
        if let AstNode::Alias { new_name, .. } = *compiler.get_node(node) {
            working_set.enter_scope();
            let id = working_set.add_decl(Box::new(LocalAlias {
                signature: Signature::build(super::field_name(compiler, new_name))
                    .rest("args", nu_protocol::SyntaxShape::Any, "Arguments")
                    .allows_unknown_args(),
                target: nu_protocol::DeclId::new(0),
                prefix: vec![],
                values: BlockId::new(0),
                needs_input: false,
                span: bindings.span(compiler.get_span(node)),
                redirections: (None, None),
            }));
            working_set.exit_scope();
            bindings.declarations.insert(DeclId::new(index), id);
        }
    }
}
pub(super) fn register(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
) -> Result<(), Vec<SourceError>> {
    for (index, &node) in compiler.decl_nodes.iter().enumerate() {
        let AstNode::Alias { new_name, old_name } = *compiler.get_node(node) else {
            continue;
        };
        let Some(resolution) = compiler.call_resolution.get(&old_name) else {
            continue;
        };
        let external =
            resolution.external && matches!(resolution.decl_id,Decl::Builtin(id) if id.get()==0);
        let target = if external {
            compiler
                .find_builtin(b"run-external")
                .and_then(|id| bindings.builtins.get(&id))
                .copied()
        } else {
            match resolution.decl_id {
                Decl::Builtin(id) => bindings.builtins.get(&id).copied(),
                Decl::Custom(id) => bindings.declarations.get(&id).copied(),
            }
        }
        .ok_or_else(|| {
            vec![source_error(
                node,
                "Alias target has no runtime declaration",
            )]
        })?;
        let mut values = vec![];
        let mut prefix = vec![];
        if external {
            for part in resolution
                .expanded_parts
                .as_ref()
                .unwrap_or(&compiler.get_call(old_name).parts)
            {
                prefix.push(Prefix::Pos(values.len()));
                values.push(*part);
            }
        } else {
            for arg in &resolution.ordered {
                match arg {
                    OrderedArg::Positional { value, .. } => {
                        prefix.push(Prefix::Pos(values.len()));
                        values.push(*value);
                    }
                    OrderedArg::Spread { value, .. } => {
                        prefix.push(Prefix::Spread(values.len()));
                        values.push(*value);
                    }
                    OrderedArg::Named {
                        name, short, value, ..
                    } => {
                        let index = value.map(|value| {
                            let index = values.len();
                            values.push(value);
                            index
                        });
                        prefix.push(Prefix::Named(name.clone(), *short, index));
                    }
                }
            }
        }
        let needs_input = values
            .iter()
            .any(|node| IrGenerator::reads_input(compiler, *node));
        let mut generator = IrGenerator::with_bindings(compiler, bindings);
        generator.generate_argument_values(node, &values, external, needs_input);
        let mut block = Block::new();
        block.ir_block = Some(generator.finish()?);
        block.span = Some(bindings.span(compiler.get_span(node)));
        let body = working_set.add_block(Arc::new(block));
        let mut signature = working_set.get_decl(target).signature();
        signature.name = super::field_name(compiler, new_name);
        let mut fixed = prefix
            .iter()
            .filter(|p| matches!(p, Prefix::Pos(_)))
            .count();
        while fixed > 0 && !signature.required_positional.is_empty() {
            signature.required_positional.remove(0);
            fixed -= 1;
        }
        while fixed > 0 && !signature.optional_positional.is_empty() {
            signature.optional_positional.remove(0);
            fixed -= 1;
        }
        if external {
            signature = Signature::build(&signature.name)
                .rest("args", nu_protocol::SyntaxShape::Any, "Arguments")
                .allows_unknown_args();
        }
        *working_set.get_decl_mut(bindings.declarations[&DeclId::new(index)]) =
            Box::new(LocalAlias {
                signature,
                target,
                prefix,
                values: body,
                needs_input,
                span: bindings.span(compiler.get_span(node)),
                redirections: working_set.get_decl(target).pipe_redirection(),
            });
    }
    Ok(())
}
use nu_protocol::IntoPipelineData;
