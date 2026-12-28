//! Register and execute directly emitted IR in the existing Nushell engine.
//!
//! Runtime `Block`s are metadata envelopes: their bodies live exclusively in
//! `ir_block`, with empty AST pipelines. No Nushell `Expression` is constructed.

mod aliases;
mod attributes;
mod definitions;
mod external;
mod modules;
mod overlays;
mod sources;

use std::{collections::HashMap, fmt, sync::Arc};

use crate::{
    compiler::{Compiler, Span as SourceSpan},
    errors::SourceError,
    id::{BuiltinId, NodeId, TypeId},
    ir_generator::{IrGenerator, source_error},
    typechecker::{Type, Types},
};
use nu_protocol::{
    BlockId, DeclId, PipelineData, PipelineExecutionData, ShellError, Span, VarId,
    ast::Block,
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet},
};

/// Correspondence between this compiler's local arenas and a particular engine.
///
/// Never use a local integer ID as a runtime ID: existing engine entries and
/// reserved variables occupy their own namespaces. Later lowering stages fill
/// the variable, command and executable-block maps through working-set APIs.
#[derive(Clone, Debug, Default)]
pub struct RuntimeBindings {
    pub variables: HashMap<VarId, VarId>,
    pub variable_definitions: HashMap<VarId, NodeId>,
    pub declarations: HashMap<DeclId, DeclId>,
    pub builtins: HashMap<BuiltinId, DeclId>,
    pub blocks: HashMap<NodeId, BlockId>,
    pub scopes: HashMap<NodeId, Arc<nu_protocol::engine::ScopeBindings>>,
    pub sources: Vec<SourceMapping>,
    pub import_commands: HashMap<NodeId, DeclId>,
    pub modules: HashMap<NodeId, nu_protocol::ModuleId>,
    pub type_aliases: HashMap<NodeId, nu_protocol::TypeAliasId>,
    pub source_commands: HashMap<NodeId, DeclId>,
}

#[derive(Clone, Debug)]
pub struct SourceMapping {
    pub local: SourceSpan,
    pub runtime: Span,
}

impl RuntimeBindings {
    /// Allocate engine IDs for every resolved local, including shadowed names.
    pub fn register_variables(
        &mut self,
        compiler: &Compiler,
        working_set: &mut StateWorkingSet<'_>,
    ) {
        for (&node, &variable) in &compiler.var_resolution {
            self.variable_definitions
                .entry(variable)
                .and_modify(|definition| {
                    if node.get() < definition.get() {
                        *definition = node;
                    }
                })
                .or_insert(node);
        }
        // Included files are appended after their uses. Arena order therefore
        // cannot identify declaration sites; scope bindings retain the actual anchors.
        for frame in &compiler.scope {
            for node in frame.variables.values() {
                if let Some(variable) = compiler.var_resolution.get(node) {
                    self.variable_definitions.insert(*variable, *node);
                }
            }
        }
        for (index, variable) in compiler.variables.iter().enumerate() {
            let local = VarId::new(index);
            let definition = self.variable_definitions.get(&local).copied();
            let span = definition.map_or(Span::unknown(), |node| {
                self.span(compiler.spans[node.get()])
            });
            let ty = compiler
                .type_info
                .as_ref()
                .and_then(|types| {
                    types
                        .variable_types
                        .get(index)
                        .map(|ty| runtime_type(compiler, types, *ty))
                })
                .unwrap_or(nu_protocol::Type::Any);
            // Upserts can extend a mutable collection's shape. Keep runtime
            // metadata conservative even while static assignment checks retain
            // the known types of existing fields.
            let ty = if variable.is_mutable
                && matches!(
                    ty,
                    nu_protocol::Type::List(_)
                        | nu_protocol::Type::Record(_)
                        | nu_protocol::Type::Table(_)
                ) {
                nu_protocol::Type::Any
            } else {
                ty
            };
            let runtime = compiler
                .prebound_variables
                .get(&local)
                .copied()
                .unwrap_or_else(|| {
                    working_set.add_variable_without_scope(span, ty, variable.is_mutable)
                });
            if !compiler.prebound_variables.contains_key(&local)
                && let Some(definition) = definition
                && let Some(variable) = working_set.get_variable_mut(runtime)
            {
                let bound_name = compiler
                    .scope
                    .iter()
                    .filter(|f| Some(f.node_id) == compiler.root)
                    .flat_map(|f| &f.variables)
                    .find(|(_, node)| compiler.var_resolution.get(node) == Some(&local))
                    .map(|(name, _)| name.as_slice())
                    .or_else(|| {
                        compiler
                            .scope
                            .iter()
                            .flat_map(|f| &f.variables)
                            .find(|(_, node)| compiler.var_resolution.get(node) == Some(&local))
                            .map(|(name, _)| name.as_slice())
                    });
                let name = if let Some(name) = bound_name {
                    name
                } else if matches!(
                    compiler.get_node(definition),
                    crate::parser::AstNode::RowReference
                ) {
                    b"it".as_slice()
                } else {
                    compiler.get_span_contents(definition)
                };
                variable.name = Some(if name.starts_with(b"$") {
                    name.to_vec()
                } else {
                    [b"$".as_slice(), name].concat()
                });
            }
            self.variables.insert(local, runtime);
            if let Some(value) = compiler.constants.get(&local)
                && !compiler.prebound_variables.contains_key(&local)
            {
                let mut value = value.clone();
                let _ = value.recurse_mut::<std::convert::Infallible>(&mut |child| {
                    let span = child.span();
                    child.set_span(self.span(SourceSpan::new(span.start, span.end)));
                    Ok(())
                });
                working_set.set_variable_const_val(runtime, value);
            }
        }
        if let Some(root) = compiler.root {
            for frame in compiler.scope.iter().filter(|frame| frame.node_id == root) {
                for (name, node) in &frame.variables {
                    if let Some(local) = compiler.var_resolution.get(node)
                        && (compiler.constants.contains_key(local)
                            || working_set.find_variable(name).is_some())
                    {
                        working_set.insert_variable_into_scope(name.clone(), self.variables[local]);
                    }
                }
            }
        }
    }

    pub fn register_sources(
        compiler: &Compiler,
        working_set: &mut StateWorkingSet<'_>,
    ) -> Result<Self, Vec<SourceError>> {
        let mut bindings = Self::default();
        for (name, start, end) in &compiler.file_offsets {
            let bytes = compiler.source.get(*start..*end).ok_or_else(|| {
                vec![source_error(
                    compiler.root.unwrap_or(NodeId::ZERO),
                    "Invalid compiler source-file span",
                )]
            })?;
            let file = working_set.add_file(name, bytes);
            bindings.sources.push(SourceMapping {
                local: SourceSpan::new(*start, *end),
                runtime: working_set.get_span_for_file(file),
            });
        }
        Ok(bindings)
    }

    pub fn span(&self, local: SourceSpan) -> Span {
        self.sources
            .iter()
            .find(|mapping| mapping.local.start <= local.start && local.end <= mapping.local.end)
            .map_or(Span::new(local.start, local.end), |mapping| {
                Span::new(
                    mapping.runtime.start + local.start - mapping.local.start,
                    mapping.runtime.start + local.end - mapping.local.start,
                )
            })
    }
}

/// Compile and register a root in a temporary working set. Merge its delta only
/// after success, so failed compilation cannot publish partial registrations.
pub fn compile(
    compiler: &Compiler,
    root: NodeId,
    working_set: &mut StateWorkingSet<'_>,
) -> Result<BlockId, Vec<SourceError>> {
    compile_with_bindings(compiler, root, working_set).map(|(block, _)| block)
}

/// Register a submission and return the explicit local-to-runtime ID mapping.
/// Hosts can retain this mapping for completion metadata after merging the
/// working-set delta; local IDs must never be treated as engine IDs.
pub fn compile_with_bindings(
    compiler: &Compiler,
    root: NodeId,
    working_set: &mut StateWorkingSet<'_>,
) -> Result<(BlockId, RuntimeBindings), Vec<SourceError>> {
    if !compiler.errors.is_empty() {
        return Err(compiler.errors.clone());
    }
    for (builtin, id) in &compiler.runtime_commands {
        if id.get() >= working_set.num_decls()
            || compiler
                .builtin_signatures
                .get(builtin)
                .is_none_or(|signature| working_set.get_decl(*id).name() != signature.name)
        {
            return Err(vec![source_error(
                root,
                "Compiler runtime declarations do not match the supplied engine",
            )]);
        }
    }
    let mut bindings = RuntimeBindings::register_sources(compiler, working_set)?;
    bindings.register_variables(compiler, working_set);
    bindings.builtins.clone_from(&compiler.runtime_commands);
    sources::allocate(compiler, &mut bindings, working_set);
    modules::allocate(compiler, &mut bindings, working_set);
    overlays::allocate(compiler, &mut bindings, working_set);
    aliases::allocate(compiler, &mut bindings, working_set);
    definitions::register(compiler, &mut bindings, working_set)?;
    aliases::register(compiler, &mut bindings, working_set)?;
    modules::register(compiler, &mut bindings, working_set)?;
    sources::register(compiler, &mut bindings, working_set)?;
    overlays::publish(compiler, &bindings, working_set)?;
    let mut generator = IrGenerator::with_bindings(compiler, &bindings);
    generator.generate_root(root);
    let ir = generator.finish()?;
    let span = compiler
        .spans
        .get(root.get())
        .copied()
        .map(|span| bindings.span(span));
    let mut block = Block::new();
    block.ir_block = Some(ir);
    block.span = span;
    block.scope_bindings = definitions::scope_bindings(compiler, &bindings, root);
    Ok((working_set.add_block(Arc::new(block)), bindings))
}

/// Convert complete local type arenas into conservative public runtime types.
/// Unsolved variables, intersections and references fall back to `Any` rather
/// than pretending to be one particular possible value.
pub fn runtime_type(compiler: &Compiler, types: &Types, ty: TypeId) -> nu_protocol::Type {
    fn convert(compiler: &Compiler, types: &Types, ty: TypeId, depth: usize) -> nu_protocol::Type {
        use nu_protocol::Type as RuntimeType;
        if depth > types.types.len() {
            return RuntimeType::Any;
        }
        let nested = |ty| convert(compiler, types, ty, depth + 1);
        match types.types.get(ty.get()) {
            Some(Type::None | Type::Nothing) => RuntimeType::Nothing,
            Some(Type::Error) => RuntimeType::Error,
            Some(Type::Number) => RuntimeType::Number,
            Some(Type::Int) => RuntimeType::Int,
            Some(Type::Float) => RuntimeType::Float,
            Some(Type::Bool) => RuntimeType::Bool,
            Some(Type::String) => RuntimeType::String,
            Some(Type::Binary) => RuntimeType::Binary,
            Some(Type::CellPath) => RuntimeType::CellPath,
            Some(Type::Closure) => RuntimeType::Closure,
            Some(Type::Range(_)) => RuntimeType::Range,
            Some(Type::List(elem)) => RuntimeType::list(nested(*elem)),
            Some(Type::Record(id)) => RuntimeType::Record(
                types.record_types[id.get()]
                    .iter()
                    .map(|(name, ty)| (field_name(compiler, *name), nested(*ty)))
                    .collect(),
            ),
            Some(Type::Table(id)) => RuntimeType::Table(
                types.table_types[id.get()]
                    .iter()
                    .map(|(name, ty)| (field_name(compiler, *name), nested(*ty)))
                    .collect(),
            ),
            Some(Type::OneOf(id)) => {
                RuntimeType::one_of(types.oneof_types[id.get()].iter().copied().map(nested))
            }
            _ => RuntimeType::Any,
        }
    }
    convert(compiler, types, ty, 0)
}

pub(crate) fn field_name(compiler: &Compiler, node: NodeId) -> String {
    let source = String::from_utf8_lossy(compiler.get_span_contents(node));
    crate::ir_generator::literal::string(&source).unwrap_or_else(|_| source.into_owned())
}

#[derive(Debug)]
pub enum ExecutionError {
    Compilation(Vec<SourceError>),
    Runtime(Box<ShellError>),
}

impl fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compilation(errors) => {
                for (index, error) in errors.iter().enumerate() {
                    if index != 0 {
                        f.write_str("\n")?;
                    }
                    f.write_str(&error.message)?;
                }
                Ok(())
            }
            Self::Runtime(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ExecutionError {}

/// Compile a resolved/typechecked root and execute the resulting IR, preserving
/// streams and the early-return flag in the returned execution data.
pub fn evaluate(
    compiler: &Compiler,
    root: NodeId,
    engine: &mut EngineState,
    stack: &mut Stack,
    input: PipelineData,
) -> Result<PipelineExecutionData, ExecutionError> {
    let mut working_set = StateWorkingSet::new(engine);
    let block_id =
        compile(compiler, root, &mut working_set).map_err(ExecutionError::Compilation)?;
    engine
        .merge_delta(working_set.render())
        .map_err(|error| ExecutionError::Runtime(Box::new(error)))?;
    evaluate_block(engine, stack, block_id, input)
        .map_err(|error| ExecutionError::Runtime(Box::new(error)))
}

/// Execute a previously registered block without recompiling it.
pub fn evaluate_block(
    engine: &EngineState,
    stack: &mut Stack,
    block_id: BlockId,
    input: PipelineData,
) -> Result<PipelineExecutionData, ShellError> {
    if block_id.get() >= engine.num_blocks() {
        return Err(
            nu_protocol::shell_error::generic::GenericError::new_internal(
                "Unknown runtime block",
                format!("Block {} is not registered in this engine", block_id.get()),
            )
            .into(),
        );
    }
    nu_engine::eval_ir_block::<WithoutDebug>(engine, stack, engine.get_block(block_id), input)
}

/// A standard shell context using the exact upstream runtime command implementations.
pub fn default_context() -> EngineState {
    let mut engine = nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
    #[cfg(feature = "plugin")]
    {
        engine = nu_cmd_plugin::add_plugin_command_context(engine);
    }
    let delta = {
        let mut working_set = StateWorkingSet::new(&engine);
        working_set.add_decl(Box::new(Print));
        working_set.render()
    };
    engine.merge_delta(delta).expect("print registration");
    for (key, value) in std::env::vars_os() {
        if let (Ok(key), Ok(value)) = (key.into_string(), value.into_string()) {
            engine.add_env_var(key, nu_protocol::Value::string(value, Span::unknown()));
        }
    }
    if let Ok(pwd) = std::env::current_dir() {
        engine.add_env_var(
            "PWD".into(),
            nu_protocol::Value::string(pwd.to_string_lossy(), Span::unknown()),
        );
    }
    engine.generate_nu_constant();
    engine
}

/// The CLI's small print equivalent avoids pulling in Nushell's interactive editor.
#[derive(Clone)]
struct Print;
impl nu_protocol::engine::Command for Print {
    fn name(&self) -> &str {
        "print"
    }
    fn description(&self) -> &str {
        "Print values to stdout or stderr."
    }
    fn signature(&self) -> nu_protocol::Signature {
        nu_protocol::Signature::build("print")
            .rest("rest", nu_protocol::SyntaxShape::Any, "Values to print")
            .switch("no-newline", "Omit the final newline", Some('n'))
            .switch("stderr", "Write to stderr", Some('e'))
            .switch("raw", "Print raw values", Some('r'))
    }
    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &nu_protocol::engine::Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        use nu_engine::CallExt;
        use nu_protocol::IntoPipelineData;
        let values: Vec<nu_protocol::Value> = call.rest(engine, stack, 0)?;
        let no_newline = call.has_flag(engine, stack, "no-newline")?;
        let stderr = call.has_flag(engine, stack, "stderr")?;
        let raw = call.has_flag(engine, stack, "raw")?;
        let streams = if values.is_empty() {
            vec![input]
        } else {
            values
                .into_iter()
                .map(IntoPipelineData::into_pipeline_data)
                .collect()
        };
        for stream in streams {
            if raw {
                stream.print_raw(engine, no_newline, stderr)?;
            } else {
                stream.print_table(engine, stack, no_newline, stderr)?;
            }
        }
        Ok(PipelineData::empty())
    }
}
