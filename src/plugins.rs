//! Host-side plugin loading using Nushell's shared engine and protocol.
//!
//! Load plugins before constructing a compiler so their command signatures and
//! runtime declaration IDs are available during local resolution and lowering.
//! The management commands retain upstream semantics: `plugin add` persists a
//! registry entry; importing that entry into source scope is a separate step.

use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

use nu_plugin_engine::{GetPlugin, PluginDeclaration, add_plugin_to_working_set};
use nu_protocol::{
    BlockId, DeprecationEntry, DynamicCompletionCallRef, DynamicSuggestion, Example, OutDest,
    PipelineData, PluginIdentity, PluginRegistryFile, RegisteredPlugin, ShellError, Signature,
    Span, Value,
    engine::{ArgType, Call, Command, CommandType, EngineState, Stack, StateWorkingSet},
    shell_error::{generic::GenericError, io::IoError},
};

/// Explicit plugin startup configuration shared by batch and interactive hosts.
/// An omitted registry does not load the developer's personal Nushell registry.
#[derive(Debug, Clone, Default)]
pub struct PluginOptions {
    pub registry: Option<PathBuf>,
    pub executables: Vec<PathBuf>,
}

impl PluginOptions {
    /// Load configured plugins before compilation or completion snapshots.
    ///
    /// A missing configured registry selects a new registry path for subsequent
    /// `plugin add` commands; initialization itself does not create any files.
    pub fn initialize(
        &self,
        engine: &mut EngineState,
        stack: &mut Stack,
    ) -> Result<(), ShellError> {
        if let Some(path) = &self.registry {
            let cwd = engine.cwd(Some(stack))?;
            let path = nu_path::expand_path_with(path, cwd, true);
            match std::fs::metadata(&path) {
                Ok(_) => {
                    load_registry(engine, &path)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    engine.plugin_path = Some(path);
                    engine.generate_nu_constant();
                }
                Err(error) => {
                    return Err(path_error(
                        error,
                        &path,
                        None,
                        "Could not inspect plugin registry",
                    ));
                }
            }
        }
        for executable in &self.executables {
            load_executable(engine, stack, executable, None)?;
        }
        Ok(())
    }
}

/// Read a registry without loading commands or touching any plugin processes.
///
/// Paths are interpreted exactly as supplied; callers preparing a source import
/// should resolve them against their host/source directory first. An empty file
/// is an empty registry, matching the plugin management commands.
pub fn read_registry(path: &Path, span: Option<Span>) -> Result<PluginRegistryFile, ShellError> {
    let mut reader = BufReader::new(
        File::open(path)
            .map_err(|error| path_error(error, path, span, "Could not open plugin registry"))?,
    );
    if reader
        .fill_buf()
        .map_err(|error| path_error(error, path, span, "Could not read plugin registry"))?
        .is_empty()
    {
        return Ok(PluginRegistryFile::default());
    }
    PluginRegistryFile::read_from(reader, span)
}

/// Load cached plugin declarations and select this registry for management
/// commands. Reading cached signatures does not start plugin processes.
///
/// Returns the names of the imported commands. Invalid entries return structured
/// errors, and no newly prepared declarations are merged on a loading failure.
/// Reloading an already known plugin can reset its shared process before merge.
pub fn load_registry(
    engine: &mut EngineState,
    path: impl AsRef<Path>,
) -> Result<Vec<String>, ShellError> {
    let cwd = engine.cwd(None)?;
    let path = nu_path::expand_path_with(path.as_ref(), cwd, true);
    let registry = read_registry(&path, None)?;
    let mut working_set = StateWorkingSet::new(engine);
    let mut commands = Vec::new();
    for item in &registry.plugins {
        let before = working_set.num_decls();
        nu_plugin_engine::load_plugin_registry_item(&mut working_set, item, None)?;
        let after = working_set.num_decls();
        wrap_plugin_declarations(&mut working_set, before..after);
        commands.extend((before..working_set.num_decls()).map(|id| {
            working_set
                .get_decl(nu_protocol::DeclId::new(id))
                .name()
                .to_owned()
        }));
    }
    engine.merge_delta(working_set.render())?;
    engine.plugin_path = Some(path);
    engine.generate_nu_constant();
    Ok(commands)
}

/// Query and load an explicit plugin executable, without changing the registry.
///
/// Relative executable paths and interpreter paths containing separators are
/// resolved against the shell's current directory. A bare interpreter name is
/// left for PATH lookup by the process launcher, matching `plugin add --shell`.
/// The executable must use the upstream `nu_plugin_*` naming convention.
pub fn load_executable(
    engine: &mut EngineState,
    stack: &mut Stack,
    executable: impl AsRef<Path>,
    shell: Option<&Path>,
) -> Result<Vec<String>, ShellError> {
    let cwd = engine.cwd(Some(stack))?;
    let path = nu_path::expand_path_with(executable.as_ref(), &cwd, true);
    let path = path
        .canonicalize()
        .map_err(|error| path_error(error, &path, None, "Could not resolve plugin executable"))?;
    let shell = shell.map(|shell| {
        if shell.file_name() == Some(shell.as_os_str()) {
            shell.to_path_buf()
        } else {
            nu_path::expand_path_with(shell, &cwd, true)
        }
    });
    let identity = PluginIdentity::new(path, shell).map_err(|_| {
        GenericError::new_internal(
            "Plugin filename is invalid",
            "plugin executable files must start with `nu_plugin_`",
        )
    })?;
    let mut working_set = StateWorkingSet::new(engine);
    let plugin = add_plugin_to_working_set(&mut working_set, &identity)?;
    // A subsequent explicit load should query the installed executable again,
    // rather than reuse signatures from a process started before an upgrade.
    plugin.reset()?;
    let prepared = (|| {
        let interface = plugin.clone().get_plugin(Some((engine, stack)))?;
        let metadata = interface.get_metadata()?;
        let signatures = interface.get_signature()?;
        Ok::<_, ShellError>((metadata, signatures))
    })();
    let (metadata, signatures) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            let _ = plugin.stop();
            return Err(error);
        }
    };
    plugin.set_metadata(Some(metadata));
    let mut commands = Vec::with_capacity(signatures.len());
    for signature in signatures {
        commands.push(signature.sig.name.clone());
        working_set.add_decl(Box::new(ScopedPluginDeclaration(Box::new(
            PluginDeclaration::new(plugin.clone(), signature),
        ))));
    }
    engine.merge_delta(working_set.render())?;
    Ok(commands)
}

/// Stop every plugin owned by a host, attempting all stops even if one fails.
/// Existing declarations remain registered and can restart their plugin later.
pub fn stop_plugins(engine: &EngineState) -> Result<(), ShellError> {
    let mut first_error = None;
    for plugin in engine.plugins() {
        if let Err(error) = plugin.stop() {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Adapt callbacks to this frontend's lexical bindings without changing the
/// runtime declaration IDs assigned by the upstream loader.
pub(crate) fn wrap_plugin_declarations(
    working_set: &mut StateWorkingSet<'_>,
    declarations: std::ops::Range<usize>,
) {
    for index in declarations {
        let id = nu_protocol::DeclId::new(index);
        let command = working_set.get_decl(id);
        if command.is_plugin()
            && command.type_id() != std::any::TypeId::of::<ScopedPluginDeclaration>()
        {
            let declaration = command.clone_box();
            *working_set.get_decl_mut(id) = Box::new(ScopedPluginDeclaration(declaration));
        }
    }
}

/// Upstream callback name lookup reads EngineState, whereas our nested command
/// names are retained in Stack's ScopeBindings. Delegate through a disposable
/// engine containing those names; process, protocol, IDs, and callbacks stay
/// upstream. Streaming callbacks retain the view via the owned execution context.
#[derive(Clone)]
struct ScopedPluginDeclaration(Box<dyn Command>);

impl Command for ScopedPluginDeclaration {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn signature(&self) -> Signature {
        self.0.signature()
    }
    fn description(&self) -> &str {
        self.0.description()
    }
    fn extra_description(&self) -> &str {
        self.0.extra_description()
    }
    fn examples(&self) -> Vec<Example<'_>> {
        self.0.examples()
    }
    fn search_terms(&self) -> Vec<&str> {
        self.0.search_terms()
    }
    fn attributes(&self) -> Vec<(String, Value)> {
        self.0.attributes()
    }
    fn deprecation_info(&self) -> Vec<DeprecationEntry> {
        self.0.deprecation_info()
    }
    fn plugin_identity(&self) -> Option<&PluginIdentity> {
        self.0.plugin_identity()
    }
    fn command_type(&self) -> CommandType {
        self.0.command_type()
    }
    fn block_id(&self) -> Option<BlockId> {
        self.0.block_id()
    }
    fn decl_span(&self) -> Option<Span> {
        self.0.decl_span()
    }
    fn pipe_redirection(&self) -> (Option<OutDest>, Option<OutDest>) {
        self.0.pipe_redirection()
    }

    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let scoped = scoped_callback_engine(engine, stack, call.head)?;
        self.0
            .run(scoped.as_ref().unwrap_or(engine), stack, call, input)
    }

    #[expect(deprecated, reason = "forward the upstream plugin completion API")]
    fn get_dynamic_completion(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: DynamicCompletionCallRef,
        arg_type: &ArgType,
        experimental: nu_protocol::engine::ExperimentalMarker,
    ) -> Result<Option<Vec<DynamicSuggestion>>, ShellError> {
        let scoped = scoped_callback_engine(engine, stack, call.call.head)?;
        self.0.get_dynamic_completion(
            scoped.as_ref().unwrap_or(engine),
            stack,
            call,
            arg_type,
            experimental,
        )
    }
}

fn scoped_callback_engine(
    engine: &EngineState,
    stack: &Stack,
    at: Span,
) -> Result<Option<EngineState>, ShellError> {
    let mut names = std::collections::HashSet::new();
    for bindings in &stack.active_scope_bindings {
        names.extend(bindings.decls.keys().cloned());
    }
    if let Some(pc) = stack.ir_instruction_index {
        for region in &stack.ir_scope_regions {
            if region.contains(pc) {
                names.extend(region.bindings.decls.keys().cloned());
            }
        }
    }
    if names.is_empty() {
        return Ok(None);
    }
    let scope = nu_engine::scope::ScopeData::new(engine, stack);
    let declarations = names
        .into_iter()
        .filter_map(|name| {
            let id = scope.find_decl(&name, at)?;
            (engine.find_decl(&name, &[]) != Some(id)).then_some((name, id))
        })
        .collect::<Vec<_>>();
    if declarations.is_empty() {
        return Ok(None);
    }
    let mut scoped = engine.clone();
    let mut working_set = StateWorkingSet::new(&scoped);
    working_set.use_decls(declarations);
    scoped.merge_delta(working_set.render())?;
    Ok(Some(scoped))
}

fn path_error(error: std::io::Error, path: &Path, span: Option<Span>, context: &str) -> ShellError {
    match span.filter(|span| *span != Span::unknown()) {
        Some(span) => IoError::new(error, span, path.to_path_buf()),
        None => IoError::new_internal_with_path(error, context, path.to_path_buf()),
    }
    .into()
}
