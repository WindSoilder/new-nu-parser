//! Register and execute directly emitted IR in the existing Nushell engine.
//!
//! Runtime `Block`s are metadata envelopes: their bodies live exclusively in
//! `ir_block`, with empty AST pipelines. No Nushell `Expression` is constructed.

mod attributes;
mod constants;
pub(crate) fn constant_path(
    c: &Compiler,
    b: &RuntimeBindings,
    ws: &mut StateWorkingSet<'_>,
    bindings: &crate::resolver::NameBindings,
    node: NodeId,
    cache: &mut HashMap<VarId, nu_protocol::Value>,
) -> Result<nu_protocol::Value, SourceError> {
    constants::evaluate_prepared(c, b, ws, bindings, node, cache)
}
mod definitions;
mod external;
mod materialized_results;
mod modules;
mod registers;

pub(crate) fn is_unsupported_alias(command: &dyn nu_protocol::engine::Command) -> bool {
    modules::is_unsupported_alias(command)
}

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
    /// Runtime IDs of local definitions proven to return metadata-free values.
    /// Only no-input binary RHS lowering consumes this conservative proof.
    pub materialized_declarations: std::collections::HashSet<DeclId>,
    pub builtins: HashMap<BuiltinId, DeclId>,
    pub blocks: HashMap<NodeId, BlockId>,
    pub scopes: HashMap<NodeId, Arc<nu_protocol::engine::ScopeBindings>>,
    pub constants: HashMap<VarId, nu_protocol::Value>,
    pub constant_expressions: HashMap<NodeId, nu_protocol::Value>,
    pub modules: HashMap<NodeId, nu_protocol::ModuleId>,
    pub sources: Vec<SourceMapping>,
}

#[derive(Clone, Debug)]
pub struct SourceMapping {
    pub local: SourceSpan,
    pub runtime: Span,
    pub file: nu_protocol::FileId,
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
                let name = compiler
                    .synthetic_variable_names
                    .get(&definition)
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| compiler.get_span_contents(definition));
                variable.name = Some(if name.starts_with(b"$") {
                    name.to_vec()
                } else {
                    [b"$".as_slice(), name].concat()
                });
            }
            self.variables.insert(local, runtime);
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
                file,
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
    constants::register(compiler, &mut bindings, working_set)?;
    let input_dependencies = IrGenerator::input_dependencies(compiler);
    definitions::register(compiler, &mut bindings, working_set, &input_dependencies)?;
    let mut generator =
        IrGenerator::with_input_dependencies(compiler, Some(&bindings), input_dependencies);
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
    block.scope_bindings = bindings.scopes.get(&root).cloned();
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
            Some(Type::Duration) => RuntimeType::Duration,
            Some(Type::Filesize) => RuntimeType::Filesize,
            Some(Type::Datetime) => RuntimeType::Date,
            Some(Type::Glob) => RuntimeType::Glob,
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
    engine = nu_cmd_extra::add_extra_command_context(engine);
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
