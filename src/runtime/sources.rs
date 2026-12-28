//! File execution services for parser-owned source/run syntax.

use super::RuntimeBindings;
use crate::{
    compiler::Compiler,
    errors::SourceError,
    ir_generator::IrGenerator,
    parser::{AstNode, Parser},
    resolver::Resolver,
    source_loading::{self, LoadedSource},
    typechecker::Typechecker,
};
use nu_protocol::{
    BlockId, DeclId, PipelineData, PipelineExecutionData, ShellError, Signature, Span, Value,
    ast::Block,
    engine::{Argument, Call, Command, EngineState, Stack, StateWorkingSet},
    shell_error::generic::GenericError,
};
use std::{borrow::Cow, path::PathBuf, sync::Arc};

#[derive(Clone)]
struct SourceCommand {
    name: String,
    body: BlockId,
    main: Option<DeclId>,
    loaded: LoadedSource,
    env: bool,
    run: bool,
    reparse: bool,
}

pub(super) fn allocate(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
) {
    let mut nodes: Vec<_> = compiler.prepared_sources.iter().collect();
    nodes.sort_by_key(|(node, _)| node.get());
    for (&node, loaded) in nodes {
        if !matches!(
            compiler.get_node(node),
            AstNode::Source { .. } | AstNode::Run { .. }
        ) {
            continue;
        }
        let body = working_set.add_block(Arc::new(Block::new()));
        bindings.blocks.insert(node, body);
        let (env, run, reparse) = match compiler.get_node(node) {
            AstNode::Source { env, .. } => (*env, false, false),
            AstNode::Run { full_reparse, .. } => (false, true, *full_reparse),
            _ => continue,
        };
        working_set.enter_scope();
        let id = working_set.add_decl(Box::new(SourceCommand {
            name: format!("<local-source-{}>", node.get()),
            body,
            main: None,
            loaded: loaded.clone(),
            env,
            run,
            reparse,
        }));
        working_set.exit_scope();
        bindings.source_commands.insert(node, id);
    }
}

pub(super) fn register(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
) -> Result<(), Vec<SourceError>> {
    for (&node, loaded) in &compiler.prepared_sources {
        if !matches!(
            compiler.get_node(node),
            AstNode::Source { .. } | AstNode::Run { .. }
        ) {
            continue;
        }
        let body = bindings.blocks[&node];
        let mut generator = IrGenerator::with_bindings(compiler, bindings);
        generator.generate_root(loaded.root);
        let ir = generator.finish()?;
        let mut block = Block::new();
        block.ir_block = Some(ir);
        block.span = Some(bindings.span(compiler.get_span(loaded.root)));
        block.scope_bindings = super::definitions::scope_bindings(compiler, bindings, loaded.root);
        *working_set.get_block_mut(body) = block;
        let main = source_loading::statements(compiler, loaded.root)
            .into_iter()
            .find_map(|node| {
                if let AstNode::Def { name, .. } = compiler.get_node(node)
                    && compiler.node_as_str(*name).trim_matches(['\'', '"']) == "main"
                {
                    compiler
                        .decl_resolution
                        .get(name)
                        .and_then(|id| bindings.declarations.get(id))
                        .copied()
                } else {
                    None
                }
            });
        let (env, run, reparse) = match compiler.get_node(node) {
            AstNode::Source { env, .. } => (*env, false, false),
            AstNode::Run { full_reparse, .. } => (false, true, *full_reparse),
            _ => continue,
        };
        *working_set.get_decl_mut(bindings.source_commands[&node]) = Box::new(SourceCommand {
            name: format!("<local-source-{}>", node.get()),
            body,
            main,
            loaded: loaded.clone(),
            env,
            run,
            reparse,
        });
    }
    Ok(())
}

impl Command for SourceCommand {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "Execute locally compiled source syntax"
    }
    fn signature(&self) -> Signature {
        Signature::build(&self.name).allows_unknown_args()
    }
    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run_with_exit_status(engine, stack, call, input)
            .map(|result| result.body)
    }
    fn run_with_exit_status(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineExecutionData, ShellError> {
        if self.loaded.path.is_none() {
            return Ok(if self.run {
                input.into()
            } else {
                PipelineExecutionData::empty()
            });
        }
        let path = self.loaded.path.as_ref().expect("path");
        if self.run && !path.is_file() {
            return Err(GenericError::new(
                "Script file not found",
                path.to_string_lossy().into_owned(),
                call.head,
            )
            .into());
        }
        let arguments = call.arguments(stack).to_vec();
        if self.reparse {
            let (fresh, body, main) = recompile(engine, stack, path, call.head)?;
            return self.execute(&fresh, stack, call.head, input, arguments, body, main);
        }
        self.execute(
            engine, stack, call.head, input, arguments, self.body, self.main,
        )
    }
}

impl SourceCommand {
    fn execute(
        &self,
        engine: &EngineState,
        caller: &mut Stack,
        span: Span,
        input: PipelineData,
        arguments: Vec<Argument>,
        body: BlockId,
        main: Option<DeclId>,
    ) -> Result<PipelineExecutionData, ShellError> {
        let path = self.loaded.path.as_ref().expect("path");
        // Name-based runtime services (for example `which`) must see the script's
        // declarations without publishing them into the caller's engine.
        let script_engine = if self.run || self.env {
            isolated_engine(engine, body)?
        } else {
            None
        };
        let engine = script_engine.as_ref().unwrap_or(engine);
        let mut file_guard = nu_engine::FileVarsGuard::new(engine, caller);
        let caller = &mut *file_guard;
        caller.add_env_var(
            "FILE_PWD".into(),
            Value::string(path.parent().unwrap_or(path).to_string_lossy(), span),
        );
        caller.add_env_var(
            "CURRENT_FILE".into(),
            Value::string(path.to_string_lossy(), span),
        );
        let result = (|| {
            if self.run || self.env {
                let mut child = Stack::with_parent(Arc::new(caller.clone()));
                child.recursion_count += 1;
                let result = if self.run
                    && let Some(main) = main
                {
                    let declaration = engine.get_decl(main);
                    let block = engine.get_block(declaration.block_id().expect("main block"));
                    let mut eval = nu_engine::CallEval::new(
                        child.clone(),
                        span,
                        span,
                        nu_engine::get_eval_block_with_early_return(engine),
                    );
                    for argument in arguments {
                        match argument {
                            Argument::Positional { val, .. } => {
                                eval.add_positional(&block.signature, Cow::Owned(val))?;
                            }
                            Argument::Spread { vals, span } => {
                                eval.add_spread(&block.signature, vals, span)?;
                            }
                            Argument::Flag {
                                data, name, short, ..
                            } => {
                                eval.add_named(
                                    &block.signature,
                                    &String::from_utf8_lossy(&data[name]),
                                    Some(String::from_utf8_lossy(&data[short]).into_owned()),
                                    None,
                                )?;
                            }
                            Argument::Named {
                                data,
                                name,
                                short,
                                val,
                                ..
                            } => {
                                eval.add_named(
                                    &block.signature,
                                    &String::from_utf8_lossy(&data[name]),
                                    Some(String::from_utf8_lossy(&data[short]).into_owned()),
                                    Some(Cow::Owned(val)),
                                )?;
                            }
                            Argument::ParserInfo { .. } => {}
                        }
                    }
                    eval.run(engine, block, input)
                } else {
                    super::evaluate_block(engine, &mut child, body, input)
                };
                if self.env {
                    nu_engine::redirect_env(engine, caller, &child);
                }
                result
            } else {
                super::evaluate_block(engine, caller, body, input)
            }
        })();
        result
    }
}

pub(super) fn isolated_engine(
    engine: &EngineState,
    body: BlockId,
) -> Result<Option<EngineState>, ShellError> {
    let Some(bindings) = &engine.get_block(body).scope_bindings else {
        return Ok(None);
    };
    let mut isolated = engine.clone();
    let mut working_set = StateWorkingSet::new(&isolated);
    working_set.use_decls(
        bindings
            .decls
            .iter()
            .map(|(name, id)| (name.clone(), *id))
            .collect(),
    );
    working_set.use_modules(
        bindings
            .modules
            .iter()
            .map(|(name, id)| (name.clone(), *id))
            .collect(),
    );
    working_set
        .last_overlay_mut()
        .visibility
        .merge_with(bindings.visibility.clone());
    let delta = working_set.render();
    isolated.merge_delta(delta)?;
    Ok(Some(isolated))
}

fn recompile(
    engine: &EngineState,
    stack: &Stack,
    path: &PathBuf,
    span: Span,
) -> Result<(EngineState, BlockId, Option<DeclId>), ShellError> {
    let fail = |message: String| {
        ShellError::Generic(GenericError::new(
            "Script compilation failed",
            message,
            span,
        ))
    };
    let contents = source_loading::read_source(path).map_err(|error| fail(error.to_string()))?;
    let mut fresh = engine.clone();
    let mut compiler = Compiler::with_engine(&fresh);
    let offset = compiler.span_offset();
    compiler.add_file(&path.to_string_lossy(), &contents);
    let (tokens, error) = crate::lexer::lex(&contents, offset);
    error.map_err(|error| fail(format!("{error:?}")))?;
    compiler = Parser::new(compiler, tokens).parse();
    let mut working_set = StateWorkingSet::new(&fresh);
    source_loading::prepare_with_stack(&mut compiler, &mut working_set, stack)
        .map_err(|errors| fail(format!("{errors:?}")))?;
    let mut resolver = Resolver::new(&compiler);
    resolver.resolve();
    compiler.merge_name_bindings(resolver.to_name_bindings());
    if !compiler.errors.is_empty() {
        return Err(fail(format!("{:?}", compiler.errors)));
    }
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    compiler.merge_types(checker.to_types());
    let root = compiler.root.expect("root");
    let (body, bindings) = super::compile_with_bindings(&compiler, root, &mut working_set)
        .map_err(|errors| fail(format!("{errors:?}")))?;
    let main = source_loading::statements(&compiler, root)
        .into_iter()
        .find_map(|node| {
            if let AstNode::Def { name, .. } = compiler.get_node(node)
                && compiler.node_as_str(*name) == "main"
            {
                compiler
                    .decl_resolution
                    .get(name)
                    .and_then(|id| bindings.declarations.get(id))
                    .copied()
            } else {
                None
            }
        });
    fresh.merge_delta(working_set.render())?;
    Ok((fresh, body, main))
}
