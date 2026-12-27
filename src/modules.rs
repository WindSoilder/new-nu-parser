//! Source ownership and lexical import metadata for the local frontend.
//!
//! Dependencies share the compiler's arenas. A file is parsed once per
//! compilation, and imports retain explicit node IDs rather than copying ASTs
//! or asking the upstream parser to load their contents.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use crate::{
    compiler::Compiler,
    errors::SourceError,
    id::{NodeId, ScopeId, VarId},
    ir_generator::{literal, source_error},
    lexer::lex,
    parser::{AstNode, Parser},
};

#[derive(Clone, Debug)]
pub struct ModuleFile {
    pub name: Vec<u8>,
    pub path: PathBuf,
    pub root: NodeId,
}

#[derive(Clone, Debug, Default)]
pub struct Sources {
    /// Expressions read during dependency preparation, rechecked against final
    /// lexical bindings before any runtime delta is committed.
    pub paths: HashMap<NodeId, (NodeId, nu_protocol::Value)>,
    pub imports: HashMap<NodeId, NodeId>,
    pub sourced: HashMap<NodeId, NodeId>,
    pub files: HashMap<NodeId, ModuleFile>,
    pub noops: HashSet<NodeId>,
    pub native_modules: HashMap<NodeId, nu_protocol::ModuleId>,
    pub native_exports: HashMap<NodeId, Exports>,
    pub native_constants: HashMap<NodeId, nu_protocol::Value>,
}

#[derive(Clone, Debug, Default)]
pub struct Exports {
    pub name: Vec<u8>,
    pub scope: Option<ScopeId>,
    /// Values are definition-name nodes, whose resolved IDs remain stable.
    pub declarations: HashMap<Vec<u8>, NodeId>,
    pub runtime_commands: HashMap<Vec<u8>, crate::id::BuiltinId>,
    pub unsupported_commands: HashMap<Vec<u8>, String>,
    pub unsupported_types: HashMap<Vec<u8>, String>,
    pub constants: HashMap<Vec<u8>, NodeId>,
    pub modules: HashMap<Vec<u8>, NodeId>,
    pub types: HashMap<Vec<u8>, NodeId>,
    pub env_blocks: Vec<NodeId>,
}

#[derive(Clone, Debug)]
pub struct Import {
    pub module: NodeId,
    pub declarations: HashMap<Vec<u8>, NodeId>,
    pub runtime_commands: HashMap<Vec<u8>, crate::id::BuiltinId>,
    pub unsupported: Vec<String>,
    pub constants: HashMap<Vec<u8>, NodeId>,
    pub modules: HashMap<Vec<u8>, NodeId>,
    pub types: HashMap<Vec<u8>, NodeId>,
    pub env_blocks: Vec<NodeId>,
}
impl Default for Import {
    fn default() -> Self {
        Self {
            module: NodeId::ZERO,
            declarations: HashMap::new(),
            runtime_commands: HashMap::new(),
            unsupported: Vec::new(),
            constants: HashMap::new(),
            modules: HashMap::new(),
            types: HashMap::new(),
            env_blocks: Vec::new(),
        }
    }
}

/// Compile-time namespace records, e.g. `$module.exported_constant`.
pub type NamespaceConstants = HashMap<VarId, Vec<(String, VarId)>>;

pub fn library_directories(
    engine: &nu_protocol::engine::EngineState,
    stack: &nu_protocol::engine::Stack,
) -> Vec<PathBuf> {
    match stack.get_env_var(engine, "NU_LIB_DIRS") {
        Some(nu_protocol::Value::List { vals, .. }) => vals
            .iter()
            .filter_map(|v| v.as_str().ok().map(PathBuf::from))
            .collect(),
        Some(nu_protocol::Value::String { val, .. }) => std::env::split_paths(&val).collect(),
        _ => Vec::new(),
    }
}

/// Load source dependencies without resolving or executing their bodies.
/// Include directories are explicit host input; relative imports use the
/// importing file's directory, then the shell working directory and includes.
pub fn prepare(compiler: Compiler, directories: &[PathBuf], cwd: &Path) -> Compiler {
    prepare_impl(compiler, directories, cwd, None)
}
pub fn prepare_with_engine(
    compiler: Compiler,
    directories: &[PathBuf],
    cwd: &Path,
    engine: &nu_protocol::engine::EngineState,
) -> Compiler {
    prepare_impl(compiler, directories, cwd, Some(engine))
}
fn prepare_impl(
    compiler: Compiler,
    directories: &[PathBuf],
    cwd: &Path,
    engine: Option<&nu_protocol::engine::EngineState>,
) -> Compiler {
    if !compiler.errors.is_empty() {
        return compiler;
    }
    let Some(root) = compiler.root else {
        return compiler;
    };
    let native_builtins = compiler
        .runtime_commands
        .iter()
        .map(|(&builtin, &id)| (id, builtin))
        .collect();
    let mut loader = Loader {
        compiler,
        directories,
        cwd,
        cache: HashMap::new(),
        active: HashSet::new(),
        visited: HashSet::new(),
        inline: Vec::new(),
        engine,
        native_cache: HashMap::new(),
        native_builtins,
        constants: Vec::new(),
        path_bindings: None,
        path_stack: Vec::new(),
        path_positions: Vec::new(),
        path_delta: None,
        path_sources: Vec::new(),
        path_values: HashMap::new(),
    };
    loader.walk(root);
    loader.compiler.root = Some(root);
    loader.compiler
}

struct Loader<'a> {
    compiler: Compiler,
    directories: &'a [PathBuf],
    cwd: &'a Path,
    cache: HashMap<PathBuf, NodeId>,
    active: HashSet<PathBuf>,
    visited: HashSet<NodeId>,
    inline: Vec<HashSet<Vec<u8>>>,
    engine: Option<&'a nu_protocol::engine::EngineState>,
    native_cache: HashMap<nu_protocol::ModuleId, NodeId>,
    native_builtins: HashMap<nu_protocol::DeclId, crate::id::BuiltinId>,
    constants: Vec<Vec<NodeId>>,
    path_bindings: Option<crate::resolver::NameBindings>,
    path_stack: Vec<ScopeId>,
    path_positions: Vec<usize>,
    path_delta: Option<nu_protocol::engine::StateDelta>,
    path_sources: Vec<crate::runtime::SourceMapping>,
    path_values: HashMap<VarId, nu_protocol::Value>,
}

impl Loader<'_> {
    fn walk(&mut self, node: NodeId) {
        if !self.visited.insert(node) {
            return;
        }
        match *self.compiler.get_node(node) {
            AstNode::Block(id) => {
                let nodes = self.compiler.blocks[id.get()].nodes.clone();
                let names = nodes
                    .iter()
                    .filter_map(|&n| {
                        let n = unwrap_export(&self.compiler, n);
                        match *self.compiler.get_node(n) {
                            AstNode::Module { name, .. } => {
                                text(&self.compiler, name).ok().map(String::into_bytes)
                            }
                            _ => None,
                        }
                    })
                    .collect();
                self.inline.push(names);
                self.constants.push(Vec::new());
                for child in nodes {
                    self.walk(child);
                }
                self.inline.pop();
                self.constants.pop();
                self.path_stack.truncate(self.constants.len());
                self.path_positions.truncate(self.constants.len());
            }
            AstNode::Const { .. } => {
                if let Some(scope) = self.constants.last_mut() {
                    scope.push(node);
                }
            }
            AstNode::Use { module, .. } | AstNode::OverlayUse { module, .. } => {
                if matches!(self.compiler.get_node(module), AstNode::Null) {
                    self.compiler.sources.noops.insert(node);
                    return;
                }
                match self.path_value(node, module) {
                    Ok(None) => {
                        self.compiler.sources.noops.insert(node);
                    }
                    Ok(Some(name))
                        if self
                            .inline
                            .iter()
                            .rev()
                            .any(|scope| scope.contains(name.as_bytes())) => {}
                    Ok(Some(name))
                        if self
                            .engine
                            .and_then(|e| e.find_module(name.as_bytes(), &[]))
                            .is_some() =>
                    {
                        if let Some(id) = self
                            .engine
                            .and_then(|e| e.find_module(name.as_bytes(), &[]))
                        {
                            let root = self.native_module(id, self.compiler.get_span(module));
                            self.compiler.sources.imports.insert(node, root);
                        }
                    }
                    Ok(Some(name)) => {
                        if let Some(path) = self.locate(node, &name) {
                            match self.load(node, path, true) {
                                Ok(root) => {
                                    self.compiler.sources.imports.insert(node, root);
                                }
                                Err(error) => self.compiler.errors.push(error),
                            }
                        }
                    }
                    Err(error) => self.compiler.errors.push(error),
                }
            }
            AstNode::Source { call } | AstNode::SourceEnv { call } => {
                let path = self.compiler.get_call(call).parts.get(1).copied();
                if path.is_some_and(|path| matches!(self.compiler.get_node(path), AstNode::Null)) {
                    self.compiler.sources.noops.insert(node);
                    return;
                }
                match path.map(|path| self.path_value(node, path)).transpose() {
                    Ok(Some(Some(name))) => match self.locate(node, &name) {
                        Some(path) => match self.load(node, path, false) {
                            Ok(root) => {
                                self.compiler.sources.sourced.insert(node, root);
                            }
                            Err(error) => self.compiler.errors.push(error),
                        },
                        None => self
                            .compiler
                            .errors
                            .push(source_error(node, format!("Source file not found: {name}"))),
                    },
                    Ok(Some(None)) => {
                        self.compiler.sources.noops.insert(node);
                    }
                    Err(error) => self.compiler.errors.push(error),
                    Ok(None) => self.compiler.errors.push(source_error(
                        node,
                        "Source paths must be compile-time strings",
                    )),
                }
            }
            _ => {
                for child in children(&self.compiler, node) {
                    self.walk(child);
                }
            }
        }
    }

    fn path_value(
        &mut self,
        statement: NodeId,
        node: NodeId,
    ) -> Result<Option<String>, SourceError> {
        if let Ok(text) = text(&self.compiler, node) {
            return Ok(Some(text));
        }
        if matches!(self.compiler.get_node(node), AstNode::Null) {
            return Ok(None);
        }
        let engine = self
            .engine
            .ok_or_else(|| source_error(node, "Constant import paths require an engine context"))?;
        let (prepared, stack) = crate::resolver::Resolver::new(&self.compiler).prepare_expression(
            node,
            &self.constants,
            self.path_bindings.take(),
            std::mem::take(&mut self.path_stack),
            &self.path_positions,
        );
        self.path_stack = stack;
        self.path_positions = self.constants.iter().map(Vec::len).collect();
        let mut ws = nu_protocol::engine::StateWorkingSet::new(engine);
        if let Some(delta) = self.path_delta.take() {
            ws.delta = delta;
        }
        for (name, start, end) in self
            .compiler
            .file_offsets
            .iter()
            .skip(self.path_sources.len())
        {
            let file = ws.add_file(name, &self.compiler.source[*start..*end]);
            self.path_sources.push(crate::runtime::SourceMapping {
                local: crate::compiler::Span::new(*start, *end),
                runtime: ws.get_span_for_file(file),
                file,
            });
        }
        let mut bindings = crate::runtime::RuntimeBindings::default();
        bindings.sources = std::mem::take(&mut self.path_sources);
        let result = if let Some(error) = prepared.errors.first() {
            Err(source_error(
                node,
                format!("Invalid constant import path: {}", error.message),
            ))
        } else {
            crate::runtime::constant_path(
                &self.compiler,
                &bindings,
                &mut ws,
                &prepared,
                node,
                &mut self.path_values,
            )
        };
        self.path_sources = bindings.sources;
        self.path_delta = Some(ws.render());
        self.path_bindings = Some(prepared);
        let value = result?;
        let result = if value.is_nothing() {
            None
        } else {
            Some(
                value
                    .as_str()
                    .map_err(|e| source_error(node, e.to_string()))?
                    .to_owned(),
            )
        };
        self.compiler.sources.paths.insert(statement, (node, value));
        Ok(result)
    }

    fn locate(&self, node: NodeId, name: &str) -> Option<PathBuf> {
        let span = self.compiler.get_span(node);
        let importer = self
            .compiler
            .file_offsets
            .iter()
            .find(|(_, start, end)| *start <= span.start && span.end <= *end)
            .and_then(|(name, _, _)| Path::new(name).parent())
            .filter(|p| !p.as_os_str().is_empty());
        let path = Path::new(name);
        let mut candidates = Vec::new();
        if path.is_absolute() {
            candidates.push(path.to_path_buf());
        } else {
            if let Some(importer) = importer {
                candidates.push(importer.join(path));
            }
            candidates.push(self.cwd.join(path));
            candidates.extend(self.directories.iter().map(|p| p.join(path)));
        }
        candidates.into_iter().find_map(|candidate| {
            let candidate = if candidate.is_dir() {
                candidate.join("mod.nu")
            } else {
                candidate
            };
            candidate
                .is_file()
                .then(|| candidate.canonicalize().ok())
                .flatten()
        })
    }

    fn native_module(&mut self, id: nu_protocol::ModuleId, span: crate::compiler::Span) -> NodeId {
        if let Some(&root) = self.native_cache.get(&id) {
            return root;
        }
        let Some(engine) = self.engine else {
            return NodeId::ZERO;
        };
        let module = engine.get_module(id).clone();
        let block = crate::id::BlockId::new(self.compiler.blocks.len());
        self.compiler
            .blocks
            .push(crate::parser::Block::new(Vec::new()));
        let root = NodeId::new(self.compiler.ast_nodes.len());
        self.compiler.ast_nodes.push(AstNode::Block(block));
        self.compiler.spans.push(span);
        self.native_cache.insert(id, root);
        self.compiler.sources.native_modules.insert(root, id);
        let mut exports = Exports {
            name: module.name.clone(),
            ..Default::default()
        };
        let mut declarations: Vec<_> = module
            .decls
            .iter()
            .map(|(n, id)| (n.clone(), *id))
            .collect();
        if let Some(id) = module.main {
            declarations.push((b"main".to_vec(), id));
        }
        for (name, id) in declarations {
            if engine.get_decl(id).is_alias()
                || crate::runtime::is_unsupported_alias(engine.get_decl(id))
            {
                exports.unsupported_commands.insert(
                    name,
                    "Persisted aliases require local alias metadata support".into(),
                );
                continue;
            }
            let builtin = if let Some(&builtin) = self.native_builtins.get(&id) {
                builtin
            } else {
                let builtin = self
                    .compiler
                    .import_runtime_declaration(id, engine.get_decl(id));
                self.native_builtins.insert(id, builtin);
                builtin
            };
            exports.runtime_commands.insert(name, builtin);
        }
        for name in module.type_aliases.keys() {
            exports.unsupported_types.insert(
                name.clone(),
                "Persisted type aliases require local type-shape import support".into(),
            );
        }
        if !module.constants.is_empty() {
            let mut bytes = Vec::new();
            let mut entries = Vec::new();
            for (name, &var) in &module.constants {
                let start = bytes.len();
                bytes.extend_from_slice(name);
                let end = bytes.len();
                bytes.push(b'\n');
                entries.push((name.clone(), var, start, end));
            }
            let offset = self.compiler.span_offset();
            self.compiler
                .add_file("<imported module constants>", &bytes);
            for (name, var, start, end) in entries {
                if let Some(value) = engine.get_constant(var) {
                    let anchor = NodeId::new(self.compiler.ast_nodes.len());
                    self.compiler.ast_nodes.push(AstNode::Variable);
                    self.compiler
                        .spans
                        .push(crate::compiler::Span::new(offset + start, offset + end));
                    self.compiler
                        .sources
                        .native_constants
                        .insert(anchor, value.clone());
                    exports.constants.insert(name, anchor);
                }
            }
        }
        for (name, &id) in &module.submodules {
            exports
                .modules
                .insert(name.clone(), self.native_module(id, span));
        }
        self.compiler.sources.native_exports.insert(root, exports);
        root
    }

    fn load(&mut self, import: NodeId, path: PathBuf, module: bool) -> Result<NodeId, SourceError> {
        if self.active.len() >= 128 {
            return Err(source_error(
                import,
                "Source dependency nesting limit exceeded",
            ));
        }
        if self.active.contains(&path) {
            return Err(source_error(
                import,
                format!("Cyclic source dependency: {}", path.display()),
            ));
        }
        if module && let Some(&root) = self.cache.get(&path) {
            return Ok(root);
        }
        let bytes = std::fs::read(&path)
            .map_err(|e| source_error(import, format!("Cannot read {}: {e}", path.display())))?;
        let offset = self.compiler.span_offset();
        self.compiler.add_file(&path.to_string_lossy(), &bytes);
        let (tokens, error) = lex(&bytes, offset);
        if let Err(error) = error {
            return Err(source_error(
                import,
                format!("Lexing {}: {:?}", path.display(), error.item),
            ));
        }
        let previous = self.compiler.root;
        self.compiler = Parser::new(std::mem::take(&mut self.compiler), tokens).parse();
        let root = self
            .compiler
            .root
            .ok_or_else(|| source_error(import, "Imported source has no root"))?;
        self.compiler.root = previous;
        let requested_name = match *self.compiler.get_node(import) {
            AstNode::Use { module, .. } | AstNode::OverlayUse { module, .. } => {
                text(&self.compiler, module).ok()
            }
            _ => None,
        };
        let name = requested_name
            .as_deref()
            .and_then(|name| Path::new(name).file_stem())
            .or_else(|| path.file_stem())
            .ok_or_else(|| source_error(import, "Module filename has no name"))?
            .to_string_lossy()
            .as_bytes()
            .to_vec();
        if module {
            self.compiler.sources.files.insert(
                root,
                ModuleFile {
                    name,
                    path: path.clone(),
                    root,
                },
            );
        }
        self.active.insert(path.clone());
        self.walk(root);
        self.active.remove(&path);
        if module {
            self.cache.insert(path, root);
        }
        Ok(root)
    }
}

pub(crate) fn unwrap_export(compiler: &Compiler, mut node: NodeId) -> NodeId {
    while let AstNode::Export { inner } = *compiler.get_node(node) {
        node = inner;
    }
    node
}

pub(crate) fn text(compiler: &Compiler, node: NodeId) -> Result<String, SourceError> {
    match compiler.get_node(node) {
        AstNode::Name | AstNode::String => {
            literal::string(compiler.node_as_str(node)).map_err(|e| source_error(node, e))
        }
        AstNode::RawString => {
            literal::raw_string(compiler.node_as_str(node)).map_err(|e| source_error(node, e))
        }
        _ => Err(source_error(
            node,
            "Import paths and members must be compile-time strings",
        )),
    }
}

/// Syntax children used by preparation. This traversal never follows import
/// graph edges; file loading owns cycle detection and dependency caching.
pub(crate) fn children(c: &Compiler, node: NodeId) -> Vec<NodeId> {
    match *c.get_node(node) {
        AstNode::Block(id) => c.blocks[id.get()].nodes.clone(),
        AstNode::Def { params, block, .. } => vec![params, block],
        AstNode::Closure { params, block } => params.into_iter().chain([block]).collect(),
        AstNode::Params(id) => c.params[id.get()].nodes.clone(),
        AstNode::PosParam { default, .. } | AstNode::FlagParam { default, .. } => {
            default.into_iter().collect()
        }
        AstNode::Module { block, .. } | AstNode::ExportEnv { block } => vec![block],
        AstNode::Export { inner }
        | AstNode::Statement(inner)
        | AstNode::Spread(inner)
        | AstNode::Not(inner) => vec![inner],
        AstNode::Let { initializer, .. } | AstNode::Const { initializer, .. } => vec![initializer],
        AstNode::Call(id) => c.calls[id.get()].parts.clone(),
        AstNode::Where { call } | AstNode::Run { call } => vec![call],
        AstNode::If {
            condition,
            then_block,
            else_block,
        } => [Some(condition), Some(then_block), else_block]
            .into_iter()
            .flatten()
            .collect(),
        AstNode::While { condition, block } => vec![condition, block],
        AstNode::For { range, block, .. } => vec![range, block],
        AstNode::Loop { block } => vec![block],
        AstNode::Try {
            try_block,
            catch_block,
            finally_block,
        } => [Some(try_block), catch_block, finally_block]
            .into_iter()
            .flatten()
            .collect(),
        AstNode::Match(id) => {
            let m = &c.matches[id.get()];
            std::iter::once(m.target)
                .chain(m.match_arms.iter().flat_map(|&(a, b)| [a, b]))
                .chain(m.guards.iter().flatten().copied())
                .collect()
        }
        AstNode::List(id) => c.lists[id.get()].items.clone(),
        AstNode::Record(id) => c.records[id.get()]
            .pairs
            .iter()
            .flat_map(|&(a, b)| [a, b])
            .collect(),
        AstNode::Table(id) => std::iter::once(c.tables[id.get()].header)
            .chain(c.tables[id.get()].cols.iter().flatten().copied())
            .collect(),
        AstNode::BinaryOp { lhs, rhs, .. } | AstNode::Range { lhs, rhs } => vec![lhs, rhs],
        AstNode::RangeBounds {
            start, next, end, ..
        } => [start, next, end].into_iter().flatten().collect(),
        AstNode::MemberAccess { target, field } => vec![target, field],
        AstNode::StringInterp(id) => c.string_interps[id.get()].parts.clone(),
        AstNode::Pipeline(id) => c.pipelines[id.get()].nodes.clone(),
        AstNode::PipeElement { expr, redirection } => {
            std::iter::once(expr).chain(redirection).collect()
        }
        AstNode::OutRedirect { target, .. }
        | AstNode::ErrRedirect { target, .. }
        | AstNode::OutErrRedirect { target, .. } => vec![target],
        AstNode::Return(value) => value.into_iter().collect(),
        _ => vec![],
    }
}
