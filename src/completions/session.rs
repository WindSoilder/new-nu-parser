//! Owned metadata captured between prompts. Reading a snapshot cannot publish
//! editing definitions or borrow mutable engine state.
use crate::{compiler::Compiler, id::NodeId, parser::AstNode, runtime::RuntimeBindings};
use nu_protocol::{
    DeclId, Signature, Type, Value, VarId,
    engine::{EngineState, Stack, StateWorkingSet},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub(crate) struct CommittedAlias {
    // The node's arena is retained with it, never copied into another arena.
    pub compiler: Arc<Compiler>,
    pub node: NodeId,
    pub signature: Signature,
    pub shadowed_runtime: Option<DeclId>,
}

impl std::fmt::Debug for CommittedAlias {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommittedAlias")
            .field("node", &self.node)
            .finish_non_exhaustive()
    }
}

/// A completion reference preserves its namespace; a local node is never a
/// runtime declaration ID. Local references address the analysis's compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionReference {
    Runtime(DeclId),
    Local(NodeId),
}

/// Exact runtime signature and declaration identity, without an upstream AST.
#[derive(Debug, Clone)]
pub struct CommandMetadata {
    pub signature: Signature,
    pub declaration: Option<DeclId>,
    pub external: bool,
}

/// A visible host variable, including optional already-computed value metadata.
#[derive(Debug, Clone)]
pub struct SessionVariable {
    pub ty: Type,
    pub value: Option<Value>,
}

/// Immutable during a request; hosts construct or refresh it between prompts.
#[derive(Debug, Clone)]
pub struct CompletionSession {
    pub(crate) commands: BTreeMap<String, CommandMetadata>,
    pub(crate) variables: BTreeMap<String, SessionVariable>,
    pub(crate) environment: BTreeMap<String, Value>,
    pub(crate) cwd: PathBuf,
    pub(crate) home: Option<PathBuf>,
    pub(crate) path: Vec<PathBuf>,
    pub(crate) show_hidden: bool,
    pub(crate) generation: u64,
    pub(crate) runtime: Option<(Arc<EngineState>, Arc<Stack>)>,
    runtime_variables: BTreeMap<String, VarId>,
    pub(crate) aliases: BTreeMap<String, CommittedAlias>,
}

impl CompletionSession {
    /// Build an isolated host-supplied environment. No process-global cwd/PATH
    /// is consulted by providers.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            commands: BTreeMap::new(),
            variables: BTreeMap::new(),
            environment: BTreeMap::new(),
            cwd: cwd.into(),
            home: None,
            path: Vec::new(),
            show_hidden: false,
            generation: 0,
            runtime: None,
            runtime_variables: BTreeMap::new(),
            aliases: BTreeMap::new(),
        }
    }

    /// Capture visible runtime metadata. A failed cwd lookup is returned to the
    /// host rather than silently substituting the process's working directory.
    pub fn from_engine(
        engine: &EngineState,
        stack: &Stack,
    ) -> Result<Self, nu_protocol::ShellError> {
        let mut session = Self::new(engine.cwd(Some(stack))?.into_std_path_buf());
        for (name, id) in engine.get_decls_sorted(false) {
            if engine.find_decl(&name, &[]) != Some(id) {
                continue;
            }
            let command = engine.get_decl(id);
            let name = String::from_utf8_lossy(&name).into_owned();
            let mut signature = command.signature();
            signature.name = name.clone();
            session.commands.insert(
                name,
                CommandMetadata {
                    signature,
                    declaration: Some(id),
                    external: command.command_type() == nu_protocol::engine::CommandType::External,
                },
            );
        }
        let working_set = StateWorkingSet::new(engine);
        for name in working_set.list_variables() {
            let Some(id) = working_set.find_variable(name) else {
                continue;
            };
            if stack.deletions.contains(&id) || stack.parent_deletions.contains(&id) {
                continue;
            }
            let variable = working_set.get_variable(id);
            let value = variable
                .const_val
                .clone()
                .or_else(|| stack.get_var(id, nu_protocol::Span::unknown()).ok());
            session.variables.insert(
                String::from_utf8_lossy(name)
                    .trim_start_matches('$')
                    .to_owned(),
                SessionVariable {
                    ty: variable.ty.clone(),
                    value,
                },
            );
        }
        session.environment.extend(stack.get_env_vars(engine));
        session.home = session
            .environment
            .get("HOME")
            .or_else(|| session.environment.get("USERPROFILE"))
            .and_then(|v| v.as_str().ok())
            .map(PathBuf::from);
        if let Some(value) = session
            .environment
            .get("PATH")
            .or_else(|| session.environment.get("Path"))
        {
            session.path = match value {
                Value::List { vals, .. } => vals
                    .iter()
                    .filter_map(|v| v.as_str().ok().map(PathBuf::from))
                    .collect(),
                Value::String { val, .. } => std::env::split_paths(val).collect(),
                _ => Vec::new(),
            };
        }
        session.runtime = Some((Arc::new(engine.clone()), Arc::new(stack.clone())));
        Ok(session)
    }

    /// Refresh between prompts, including variable values and cwd/PATH changes.
    /// The host keeps execution state; this method only captures read-only
    /// metadata and increments this session's generation, even without new defs.
    pub fn refresh(
        &mut self,
        engine: &EngineState,
        stack: &Stack,
    ) -> Result<(), nu_protocol::ShellError> {
        let mut fresh = Self::from_engine(engine, stack)?;
        fresh.show_hidden = self.show_hidden;
        fresh.generation = self.generation.wrapping_add(1);
        fresh.aliases = self
            .aliases
            .iter()
            .filter(|(name, alias)| {
                engine.find_decl(name.as_bytes(), &[]) == alias.shadowed_runtime
            })
            .map(|(name, alias)| (name.clone(), alias.clone()))
            .collect();
        fresh.runtime_variables.clone_from(&self.runtime_variables);
        for (name, id) in &self.runtime_variables {
            let visible = StateWorkingSet::new(engine).find_variable(name.as_bytes());
            if id.get() >= engine.num_vars()
                || stack.deletions.contains(id)
                || stack.parent_deletions.contains(id)
                || visible.is_some_and(|visible| visible != *id)
            {
                fresh.runtime_variables.remove(name);
                continue;
            }
            let variable = engine.get_var(*id);
            fresh.variables.insert(
                name.clone(),
                SessionVariable {
                    ty: variable.ty.clone(),
                    value: variable
                        .const_val
                        .clone()
                        .or_else(|| stack.get_var(*id, nu_protocol::Span::unknown()).ok()),
                },
            );
        }
        for (name, alias) in &fresh.aliases {
            fresh.commands.insert(
                name.clone(),
                CommandMetadata {
                    signature: alias.signature.clone(),
                    declaration: None,
                    external: false,
                },
            );
        }
        *self = fresh;
        Ok(())
    }

    /// Retain metadata from a strictly validated, registered submission.
    ///
    /// Call only after merging the delta returned by `compile_with_bindings`.
    /// The host decides whether to record before or after execution; runtime
    /// errors cannot undo effects the submitted code already performed.
    pub fn record_submission(
        &mut self,
        compiler: &Compiler,
        bindings: &RuntimeBindings,
        engine: &EngineState,
        stack: &Stack,
    ) -> Result<(), String> {
        if !compiler.errors.is_empty() {
            return Err("Cannot record a submission with compiler errors".into());
        }
        let root = compiler.root.ok_or("Submission has no root")?;
        let AstNode::Block(block) = *compiler.get_node(root) else {
            return Err("Submission root is not a block".into());
        };
        for (_, start, end) in &compiler.file_offsets {
            let mapping = bindings
                .sources
                .iter()
                .find(|mapping| mapping.local.start == *start && mapping.local.end == *end)
                .ok_or("Submission source has no runtime mapping")?;
            let source = compiler
                .source
                .get(*start..*end)
                .ok_or("Submission source span is invalid")?;
            if Some(source) != engine.try_get_file_contents(mapping.runtime) {
                return Err("Submission sources are not registered in this engine".into());
            }
        }
        // Validate mappings before changing any retained state.
        for frame in compiler.scope.iter().filter(|frame| frame.node_id == root) {
            for node in frame.variables.values() {
                let id = compiler
                    .var_resolution
                    .get(node)
                    .and_then(|id| bindings.variables.get(id))
                    .ok_or("Submission variable has no runtime mapping")?;
                if id.get() >= engine.num_vars() {
                    return Err("Submission variable is not registered in this engine".into());
                }
                let variable = engine.get_var(*id);
                if variable.declaration_span != bindings.span(compiler.get_span(*node))
                    || variable
                        .name
                        .as_deref()
                        .map(|name| name.strip_prefix(b"$").unwrap_or(name))
                        != Some(
                            compiler
                                .get_span_contents(*node)
                                .strip_prefix(b"$")
                                .unwrap_or(compiler.get_span_contents(*node)),
                        )
                {
                    return Err(
                        "Submission variable mapping belongs to a different declaration".into(),
                    );
                }
            }
        }
        for (local, id) in &bindings.declarations {
            if id.get() >= engine.num_decls()
                || compiler
                    .decls
                    .get(local.get())
                    .is_none_or(|decl| decl.name != engine.get_decl(*id).name())
            {
                return Err("Submission declarations are not registered in this engine".into());
            }
        }
        let mut next = self.clone();
        for frame in compiler.scope.iter().filter(|frame| frame.node_id == root) {
            for (name, node) in &frame.variables {
                if let Some(id) = compiler
                    .var_resolution
                    .get(node)
                    .and_then(|id| bindings.variables.get(id))
                {
                    next.runtime_variables.insert(
                        String::from_utf8_lossy(name).trim_start_matches('$').into(),
                        *id,
                    );
                }
            }
        }
        for &node in &compiler.blocks[block.get()].nodes {
            if let AstNode::Def { name, .. } | AstNode::Extern { name, .. } =
                *compiler.get_node(node)
                && let Some(name_text) = super::scope::name_text(compiler, name)
            {
                if compiler
                    .decl_resolution
                    .get(&name)
                    .and_then(|local| bindings.declarations.get(local))
                    .is_none()
                {
                    return Err("Submission command has no runtime mapping".into());
                }
                next.aliases.remove(&name_text);
            }
        }
        next.refresh(engine, stack)
            .map_err(|error| error.to_string())?;
        let snapshot = Arc::new(compiler.clone());
        for &node in &compiler.blocks[block.get()].nodes {
            if let AstNode::Alias { new_name, .. } = *compiler.get_node(node)
                && let Some(name) = super::scope::name_text(compiler, new_name)
                && let Some(signature) =
                    super::metadata::committed_alias_signature(compiler, node, bindings, &next)
            {
                next.commands.insert(
                    name.clone(),
                    CommandMetadata {
                        signature: signature.clone(),
                        declaration: None,
                        external: false,
                    },
                );
                let shadowed_runtime = engine.find_decl(name.as_bytes(), &[]);
                next.aliases.insert(
                    name,
                    CommittedAlias {
                        compiler: snapshot.clone(),
                        node,
                        signature,
                        shadowed_runtime,
                    },
                );
            }
        }
        next.changed();
        *self = next;
        Ok(())
    }

    pub fn commands(&self) -> &BTreeMap<String, CommandMetadata> {
        &self.commands
    }
    pub fn variables(&self) -> &BTreeMap<String, SessionVariable> {
        &self.variables
    }
    pub fn environment(&self) -> &BTreeMap<String, Value> {
        &self.environment
    }
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn insert_command(&mut self, signature: Signature) {
        self.aliases.remove(&signature.name);
        self.commands.insert(
            signature.name.clone(),
            CommandMetadata {
                signature,
                declaration: None,
                external: false,
            },
        );
        self.changed();
    }
    pub fn insert_command_metadata(&mut self, metadata: CommandMetadata) {
        self.aliases.remove(&metadata.signature.name);
        self.commands
            .insert(metadata.signature.name.clone(), metadata);
        self.changed();
    }
    pub fn insert_variable(&mut self, name: impl Into<String>, ty: Type, value: Option<Value>) {
        let name = name.into().trim_start_matches('$').to_owned();
        self.runtime_variables.remove(&name);
        self.variables.insert(name, SessionVariable { ty, value });
        self.changed();
    }
    /// Forget a host-maintained variable, including its persisted runtime ID.
    pub fn remove_variable(&mut self, name: &str) {
        let name = name.trim_start_matches('$');
        self.variables.remove(name);
        self.runtime_variables.remove(name);
        self.changed();
    }
    /// Forget retained completion metadata for a command or frontend alias.
    pub fn remove_command(&mut self, name: &str) {
        self.commands.remove(name);
        self.aliases.remove(name);
        self.changed();
    }
    pub fn set_cwd(&mut self, cwd: impl Into<PathBuf>) {
        self.cwd = cwd.into();
        self.changed();
    }
    pub fn set_home(&mut self, home: Option<PathBuf>) {
        self.home = home;
        self.changed();
    }
    pub fn set_path(&mut self, path: Vec<PathBuf>) {
        self.path = path;
        self.changed();
    }
    pub fn set_show_hidden(&mut self, show: bool) {
        self.show_hidden = show;
        self.changed();
    }
    /// Update environment metadata and the corresponding path settings together.
    pub fn set_environment(&mut self, name: impl Into<String>, value: Value) {
        let name = name.into();
        match name.as_str() {
            "HOME" | "USERPROFILE" => self.home = value.as_str().ok().map(PathBuf::from),
            "PWD" => {
                if let Ok(path) = value.as_str() {
                    self.cwd = PathBuf::from(path);
                }
            }
            "PATH" | "Path" => {
                self.path = match &value {
                    Value::List { vals, .. } => vals
                        .iter()
                        .filter_map(|v| v.as_str().ok().map(PathBuf::from))
                        .collect(),
                    Value::String { val, .. } => std::env::split_paths(val).collect(),
                    _ => Vec::new(),
                }
            }
            _ => {}
        }
        self.environment.insert(name, value);
        self.changed();
    }
    fn changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
}
