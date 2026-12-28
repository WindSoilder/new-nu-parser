#[path = "resolver_overlays.rs"]
mod overlay_resolution;
use crate::protocol::{CustomInfo, Declaration, DeclarationInfo};
use crate::{
    compiler::Compiler,
    errors::{Severity, SourceError},
    id::{BuiltinId, DeclId, NodeId, PipelineId, ScopeId, TypeDeclId, VarId},
    parser::AstNode,
};
use std::collections::HashMap;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum FrameType {
    /// Default scope frame marking the scope of a block/closure
    Scope,
    /// Immutable frame brought in by an overlay
    Overlay,
    /// Mutable frame inserted after activating an overlay to prevent mutating the overlay frame
    Light,
}

#[derive(Debug, Clone)]
pub struct Frame {
    pub frame_type: FrameType,
    pub variables: HashMap<Vec<u8>, NodeId>,
    pub type_decls: HashMap<Vec<u8>, NodeId>,
    pub decls: HashMap<Vec<u8>, NodeId>,
    /// Runtime commands imported inside this lexical scope.
    pub runtime_commands: HashMap<Vec<u8>, BuiltinId>,
    pub modules: HashMap<Vec<u8>, NodeId>,
    pub hidden: crate::modules::FrameNames,
    /// Node that defined the scope frame (e.g., a block or overlay)
    pub node_id: NodeId,
    pub parent: Option<ScopeId>,
}

impl Frame {
    pub fn new(scope_type: FrameType, node_id: NodeId) -> Self {
        Frame {
            frame_type: scope_type,
            variables: HashMap::new(),
            type_decls: HashMap::new(),
            decls: HashMap::new(),
            runtime_commands: HashMap::new(),
            modules: HashMap::new(),
            hidden: Default::default(),
            node_id,
            parent: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Variable {
    pub is_mutable: bool,
}

#[derive(Debug, Clone)]
pub enum TypeDecl {
    /// A type parameter. Holds the parameter name node
    Param(NodeId),
    /// A declaration-site type expression, expanded lazily by typechecking.
    Alias(NodeId),
}

#[derive(Debug, Clone, Copy)]
pub enum Decl {
    Custom(DeclId),
    Builtin(BuiltinId),
}

#[derive(Debug, Clone)]
pub enum ResolvedParam {
    /// A parameter declared by a custom command. The node points at the parameter declaration.
    Custom(NodeId),
    /// A parameter declared by a builtin command. The index is relative to the corresponding
    /// `Signature` field selected by the `ResolvedArg` variant.
    Builtin(usize),
}

#[derive(Debug, Clone)]
pub enum ResolvedArg {
    RequiedPosParam {
        param: ResolvedParam,
        value: NodeId,
    },
    FlagParam {
        param: ResolvedParam,
        value: Option<NodeId>,
    },
    SwitchFlagParam {
        param: ResolvedParam,
        is_on: bool,
    },
    OptionalPosParam {
        param: ResolvedParam,
        value: Option<NodeId>,
    },
    RestParam {
        param: ResolvedParam,
        values: Vec<NodeId>,
    },
}

/// Arguments in source evaluation order, independent of signature grouping.
#[derive(Debug, Clone)]
pub enum OrderedArg {
    Positional {
        value: NodeId,
        binding: Option<ResolvedParam>,
    },
    Spread {
        value: NodeId,
        binding: Option<ResolvedParam>,
    },
    Named {
        source: NodeId,
        name: String,
        short: Option<char>,
        value: Option<NodeId>,
        attached: bool,
        binding: Option<ResolvedParam>,
    },
}

#[derive(Debug, Clone)]
pub struct CallResolution {
    pub decl_id: Decl,
    pub resolved: Vec<ResolvedArg>,
    pub head_parts: usize,
    pub ordered: Vec<OrderedArg>,
    /// Alias expansion uses existing local AST nodes in prefix/argument order.
    pub expanded_parts: Option<Vec<NodeId>>,
    pub external: bool,
}

impl CallResolution {
    pub fn new(decl_id: Decl) -> Self {
        Self {
            decl_id,
            resolved: vec![],
            head_parts: 1,
            ordered: vec![],
            expanded_parts: None,
            external: false,
        }
    }

    pub fn get_custom_decl_info<'a>(&self, compiler: &'a Compiler) -> &'a CustomInfo {
        match self.decl_id {
            Decl::Custom(decl_id) => {
                let info = &compiler.decls[decl_id.get()].info;
                match info {
                    DeclarationInfo::Custom(custom_info) => custom_info,
                    DeclarationInfo::Default => panic!("internal error: decl is not a custom decl"),
                }
            }
            _ => panic!("internal error: decl is not a custom decl"),
        }
    }
}

/// Fields extracted from Resolver
pub struct NameBindings {
    pub scope: Vec<Frame>,
    pub scope_stack: Vec<ScopeId>,
    pub variables: Vec<Variable>,
    pub var_resolution: HashMap<NodeId, VarId>,
    pub type_decls: Vec<TypeDecl>,
    pub type_resolution: HashMap<NodeId, TypeDeclId>,
    pub decls: Vec<Declaration>,
    pub decl_nodes: Vec<NodeId>,
    pub decl_resolution: HashMap<NodeId, DeclId>,
    pub call_resolution: HashMap<NodeId, CallResolution>,
    pub constants: HashMap<VarId, nu_protocol::Value>,
    pub modules: HashMap<NodeId, crate::modules::ModuleInfo>,
    pub import_effects: HashMap<NodeId, crate::modules::ImportEffect>,
    pub hidden_effects: HashMap<NodeId, crate::modules::FrameNames>,
    pub overlay_sessions: HashMap<NodeId, crate::overlays::OverlaySession>,
    pub overlay_effects: HashMap<NodeId, crate::overlays::OverlayEffect>,
    pub errors: Vec<SourceError>,
}

impl NameBindings {
    pub fn new() -> Self {
        Self {
            scope: vec![],
            scope_stack: vec![],
            variables: vec![],
            var_resolution: HashMap::new(),
            type_decls: vec![],
            type_resolution: HashMap::new(),
            decls: vec![],
            decl_nodes: vec![],
            decl_resolution: HashMap::new(),
            call_resolution: HashMap::new(),
            constants: HashMap::new(),
            modules: HashMap::new(),
            import_effects: HashMap::new(),
            hidden_effects: HashMap::new(),
            overlay_sessions: HashMap::new(),
            overlay_effects: HashMap::new(),
            errors: vec![],
        }
    }
}

impl Default for NameBindings {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Resolver<'a> {
    // Immutable reference to a compiler after the first parsing pass
    pub compiler: &'a Compiler,

    /// All scope frames ever entered, indexed by ScopeId
    pub scope: Vec<Frame>,
    /// Stack of currently entered scope frames
    pub scope_stack: Vec<ScopeId>,
    /// Variables, indexed by VarId
    pub variables: Vec<Variable>,
    /// Mapping of variable's name node -> Variable
    pub var_resolution: HashMap<NodeId, VarId>,
    /// Type declarations, indexed by TypeDeclId
    pub type_decls: Vec<TypeDecl>,
    /// Mapping of type decl's name node -> TypeDecl
    pub type_resolution: HashMap<NodeId, TypeDeclId>,
    /// Declarations (commands, aliases, etc.), indexed by DeclId
    pub decls: Vec<Declaration>,
    /// Declaration nodes, indexed by DeclId
    pub decl_nodes: Vec<NodeId>,
    /// Mapping of decl's name node -> Command
    pub decl_resolution: HashMap<NodeId, DeclId>,
    /// Mapping of caller node -> Resolved callee node.
    pub call_resolution: HashMap<NodeId, CallResolution>,
    pub constants: HashMap<VarId, nu_protocol::Value>,
    pub modules: HashMap<NodeId, crate::modules::ModuleInfo>,
    pub import_effects: HashMap<NodeId, crate::modules::ImportEffect>,
    pub hidden_effects: HashMap<NodeId, crate::modules::FrameNames>,
    pub overlay_sessions: HashMap<NodeId, crate::overlays::OverlaySession>,
    pub overlay_effects: HashMap<NodeId, crate::overlays::OverlayEffect>,
    /// Compile-time library paths visible at each source/run site.
    pub source_directories: HashMap<NodeId, nu_protocol::Value>,
    alias_scopes: HashMap<DeclId, Vec<ScopeId>>,
    resolving_alias: Option<Vec<u8>>,
    file_module_boundaries: Vec<usize>,
    overlay_contexts: HashMap<ScopeId, overlay_resolution::OverlayContext>,
    /// Errors encountered during name binding
    pub errors: Vec<SourceError>,
}

impl<'a> Resolver<'a> {
    pub fn new(compiler: &'a Compiler) -> Self {
        let mut resolver = Self {
            compiler,
            scope: vec![],
            scope_stack: vec![],
            variables: vec![],
            var_resolution: HashMap::new(),
            type_decls: vec![],
            type_resolution: HashMap::new(),
            decls: vec![],
            decl_nodes: vec![],
            decl_resolution: HashMap::new(),
            call_resolution: HashMap::new(),
            constants: compiler.constants.clone(),
            modules: compiler.modules.clone(),
            import_effects: HashMap::new(),
            hidden_effects: HashMap::new(),
            overlay_sessions: HashMap::new(),
            overlay_effects: HashMap::new(),
            source_directories: HashMap::new(),
            errors: vec![],
            alias_scopes: HashMap::new(),
            resolving_alias: None,
            file_module_boundaries: vec![],
            overlay_contexts: HashMap::new(),
        };
        resolver.scope = compiler.scope.clone();
        resolver.variables = compiler.variables.clone();
        resolver.var_resolution = compiler.var_resolution.clone();
        resolver.type_decls = compiler.type_decls.clone();
        resolver.type_resolution = compiler.type_resolution.clone();
        resolver.decls = compiler.decls.clone();
        resolver.decl_nodes = compiler.decl_nodes.clone();
        resolver.decl_resolution = compiler.decl_resolution.clone();
        resolver.call_resolution = compiler.call_resolution.clone();
        if resolver.scope.is_empty()
            && (!compiler.imported_type_aliases.is_empty() || !compiler.imported_modules.is_empty())
        {
            let anchor = compiler
                .imported_type_aliases
                .values()
                .chain(compiler.imported_modules.values())
                .next()
                .copied()
                .expect("import");
            resolver.scope.push(Frame::new(FrameType::Scope, anchor));
        }
        if !resolver.scope.is_empty() {
            resolver.scope_stack.push(ScopeId::ZERO);
        }
        if !resolver.scope.is_empty() {
            resolver.scope[0]
                .modules
                .extend(compiler.imported_modules.clone());
        }
        for (name, ty) in &compiler.imported_type_aliases {
            let id = TypeDeclId::new(resolver.type_decls.len());
            resolver.type_decls.push(TypeDecl::Alias(*ty));
            resolver.scope[0].type_decls.insert(name.clone(), *ty);
            resolver.type_resolution.insert(*ty, id);
        }
        resolver
    }

    /// Create a resolver carrying a host-provided visible scope. This is used
    /// for fresh REPL submissions: imported variables retain their local IDs
    /// and resolve through the synthetic seed frame, while the submitted root
    /// receives a new child frame.
    pub fn with_seeded_bindings(compiler: &'a Compiler) -> Self {
        Self::new(compiler)
    }

    pub fn to_name_bindings(self) -> NameBindings {
        NameBindings {
            scope: self.scope,
            scope_stack: self.scope_stack,
            variables: self.variables,
            var_resolution: self.var_resolution,
            type_decls: self.type_decls,
            type_resolution: self.type_resolution,
            decls: self.decls,
            decl_nodes: self.decl_nodes,
            decl_resolution: self.decl_resolution,
            call_resolution: self.call_resolution,
            constants: self.constants,
            modules: self.modules,
            import_effects: self.import_effects,
            hidden_effects: self.hidden_effects,
            overlay_sessions: self.overlay_sessions,
            overlay_effects: self.overlay_effects,
            errors: self.errors,
        }
    }

    pub fn print(&self) {
        let output = self.display_state();
        print!("{output}");
    }

    #[allow(clippy::format_collect)]
    pub fn display_state(&self) -> String {
        let mut result = String::new();

        result.push_str("==== SCOPE ====\n");
        for (i, scope) in self.scope.iter().enumerate() {
            result.push_str(&format!(
                "{i}: Frame {0:?}, node_id: {1:?}",
                scope.frame_type, scope.node_id
            ));

            let mut vars: Vec<String> = scope
                .variables
                .iter()
                .map(|(name, id)| format!("{0}: {id:?}", String::from_utf8_lossy(name)))
                .collect();

            let mut types: Vec<String> = scope
                .type_decls
                .iter()
                .map(|(name, id)| format!("{0}: {id:?}", String::from_utf8_lossy(name)))
                .collect();

            let mut decls: Vec<String> = scope
                .decls
                .iter()
                .map(|(name, id)| format!("{0}: {id:?}", String::from_utf8_lossy(name)))
                .collect();

            if vars.is_empty() && types.is_empty() && decls.is_empty() {
                result.push_str(" (empty)\n");
                continue;
            }

            result.push('\n');

            if !vars.is_empty() {
                vars.sort();
                let line_var = format!("  variables: [ {0} ]\n", vars.join(", "));
                result.push_str(&line_var);
            }

            if !types.is_empty() {
                types.sort();
                let line_type = format!("  type decls: [ {0} ]\n", types.join(", "));
                result.push_str(&line_type);
            }

            if !decls.is_empty() {
                decls.sort();
                let line_decl = format!("      decls: [ {0} ]\n", decls.join(", "));
                result.push_str(&line_decl);
            }
        }

        if !self.errors.is_empty() {
            result.push_str("==== SCOPE ERRORS ====\n");
            for error in &self.errors {
                result.push_str(&format!(
                    "{:?} (NodeId {}): {}\n",
                    error.severity,
                    error.node_id.get(),
                    error.message
                ));
            }
        }

        result
    }

    fn runtime_builtin(&self, name: &[u8]) -> Option<BuiltinId> {
        if !self.file_module_boundaries.is_empty() {
            return self
                .compiler
                .module_builtins
                .get(name)
                .copied()
                .or_else(|| self.compiler.find_builtin(name));
        }
        let original = self.compiler.find_builtin(name)?;
        if self
            .compiler
            .runtime_commands
            .get(&original)
            .is_some_and(|id| self.runtime_hidden(*id))
        {
            self.compiler
                .module_builtins
                .get(name)
                .copied()
                .or(Some(original))
        } else {
            Some(original)
        }
    }
    pub fn command_hidden(&self, name: &[u8]) -> bool {
        self.runtime_builtin(name)
            .and_then(|id| self.compiler.runtime_commands.get(&id))
            .is_some_and(|id| self.runtime_hidden(*id))
    }
    fn runtime_hidden(&self, id: nu_protocol::DeclId) -> bool {
        for scope in self.scope_stack.iter().rev() {
            let hidden = &self.scope[scope.get()].hidden;
            if hidden.used_runtime_commands.contains(&id) {
                return false;
            }
            if hidden.runtime_commands.contains(&id) {
                return true;
            }
        }
        false
    }
    fn local_hidden(&self, id: DeclId) -> bool {
        for scope in self.scope_stack.iter().rev() {
            let hidden = &self.scope[scope.get()].hidden;
            if hidden.used_local_commands.contains(&id) {
                return false;
            }
            if hidden.local_commands.contains(&id) {
                return true;
            }
        }
        false
    }
    pub fn find_module(&self, name: &[u8]) -> Option<NodeId> {
        for scope in self.scope_stack.iter().rev() {
            let frame = &self.scope[scope.get()];
            if frame.hidden.modules.contains(name) {
                return None;
            }
            if let Some(id) = frame.modules.get(name) {
                return Some(*id);
            }
        }
        None
    }
    fn resolve_module(&mut self, node: NodeId, name: NodeId, block: Option<NodeId>) {
        self.record_source_directories(node);
        let body = block.or_else(|| self.compiler.prepared_sources.get(&node).map(|s| s.root));
        let module_name = if block.is_some() {
            crate::modules::text(self.compiler, name)
        } else if let Some(path) = self
            .compiler
            .prepared_sources
            .get(&node)
            .and_then(|s| s.path.as_ref())
        {
            crate::modules::file_module_name(path)
        } else {
            return;
        };
        if let Some(body) = body {
            self.build_module(node, module_name.clone(), body);
            if let Some(scope) = self.scope_stack.last() {
                self.scope[scope.get()].modules.insert(module_name, node);
            }
        }
    }
    fn build_module(&mut self, node: NodeId, name: Vec<u8>, body: NodeId) {
        let file_module = self.compiler.prepared_sources.contains_key(&node);
        if file_module {
            self.file_module_boundaries.push(self.scope_stack.len());
        }
        self.enter_scope(body);
        let nodes = self.compiler.get_block(body).nodes.clone();
        for &inner in &nodes {
            let inner = crate::modules::declaration(self.compiler, inner);
            if !matches!(
                self.compiler.get_node(inner),
                AstNode::Def { .. }
                    | AstNode::Extern { .. }
                    | AstNode::Alias { .. }
                    | AstNode::Const { .. }
                    | AstNode::TypeAlias { .. }
                    | AstNode::Module { .. }
                    | AstNode::Use { .. }
                    | AstNode::Hide { .. }
                    | AstNode::ExportEnv { .. }
                    | AstNode::Export(_)
                    | AstNode::PluginUse(_)
            ) {
                self.error(
                    "Module bodies accept declarations and imports, not executable statements",
                    inner,
                );
            }
        }
        self.resolve_statements(body);
        let frame_id = self.exit_scope();
        let frame = self.scope[frame_id.get()].clone();
        let mut info = crate::modules::ModuleInfo::new(name, node, Some(body));
        info.path = self
            .compiler
            .prepared_sources
            .get(&node)
            .and_then(|s| s.path.clone());
        for &statement in &nodes {
            let statement = match *self.compiler.get_node(statement) {
                AstNode::Statement(inner) => inner,
                _ => statement,
            };
            match *self.compiler.get_node(statement) {
                AstNode::Export(Some(inner)) => match *self.compiler.get_node(inner) {
                    AstNode::Def { name, .. }
                    | AstNode::Extern { name, .. }
                    | AstNode::Alias { new_name: name, .. } => {
                        let name = crate::modules::text(self.compiler, name);
                        if name == b"main"
                            && matches!(self.compiler.get_node(inner), AstNode::Alias { .. })
                        {
                            self.error(
                                "An alias named main cannot be exported from a module",
                                inner,
                            );
                        } else if let Some(id) = frame.decls.get(&name) {
                            info.exports.decls.insert(name, *id);
                        }
                    }
                    AstNode::Const { variable_name, .. } => {
                        let name = crate::modules::text(self.compiler, variable_name);
                        let name = name.strip_prefix(b"$").unwrap_or(&name).to_vec();
                        if let Some(id) = frame.variables.get(&name) {
                            info.exports.variables.insert(name, *id);
                        }
                    }
                    AstNode::TypeAlias { name, .. } => {
                        let name = crate::modules::text(self.compiler, name);
                        if let Some(id) = frame.type_decls.get(&name) {
                            info.exports.type_decls.insert(name, *id);
                        }
                    }
                    AstNode::Module { .. } => {
                        if let Some(module) = self.modules.get(&inner) {
                            info.exports.modules.insert(module.name.clone(), inner);
                        }
                    }
                    AstNode::Use { .. } => {
                        if let Some(effect) = self.import_effects.get(&inner) {
                            for name in &effect.introduced.commands {
                                if let Some(id) = frame.decls.get(name) {
                                    info.exports.decls.insert(name.clone(), *id);
                                }
                                if let Some(id) = frame.runtime_commands.get(name) {
                                    info.exports.runtime_commands.insert(name.clone(), *id);
                                }
                            }
                            for name in &effect.introduced.variables {
                                if let Some(id) = frame.variables.get(name) {
                                    info.exports.variables.insert(name.clone(), *id);
                                }
                            }
                            for name in &effect.introduced.types {
                                if let Some(id) = frame.type_decls.get(name) {
                                    info.exports.type_decls.insert(name.clone(), *id);
                                }
                            }
                            for name in &effect.introduced.modules {
                                if let Some(id) = frame.modules.get(name) {
                                    info.exports.modules.insert(name.clone(), *id);
                                }
                            }
                        }
                    }
                    _ => self.error("Unsupported exported declaration", inner),
                },
                AstNode::ExportEnv { block } => info.env_blocks.push(block),
                _ => {}
            }
        }
        self.modules.insert(node, info);
        if file_module {
            self.file_module_boundaries.pop();
        }
    }
    fn resolve_import(
        &mut self,
        node: NodeId,
        head: NodeId,
        members: crate::id::CallId,
        hide: bool,
    ) {
        self.record_source_directories(node);
        if matches!(
            self.compiler.get_node(head),
            AstNode::Variable | AstNode::Block(_)
        ) {
            self.resolve_node(head);
        }
        let name = if matches!(
            self.compiler.get_node(head),
            AstNode::Name | AstNode::String | AstNode::RawString
        ) {
            crate::modules::text(self.compiler, head)
        } else {
            match crate::const_eval::evaluate(
                self.compiler,
                head,
                &self.var_resolution,
                &self.constants,
                &self.call_resolution,
            )
            .and_then(|v| {
                v.as_str()
                    .map(|s| s.as_bytes().to_vec())
                    .map_err(|e| crate::ir_generator::source_error(head, e.to_string()))
            }) {
                Ok(name) => name,
                Err(e) => {
                    self.errors.push(e);
                    return;
                }
            }
        };
        let mut module = self.find_module(&name);
        if module.is_none()
            && !hide
            && let Some(source) = self.compiler.prepared_sources.get(&node)
        {
            let module_name = source
                .path
                .as_ref()
                .map(|p| crate::modules::file_module_name(p))
                .unwrap_or_else(|| name.clone());
            self.build_module(node, module_name.clone(), source.root);
            if let Some(scope) = self.scope_stack.last() {
                self.scope[scope.get()].modules.insert(module_name, node);
            }
            module = Some(node);
        }
        let pattern = self.compiler.calls[members.get()].parts.clone();
        if let Some(module) = module {
            let mut effect = crate::modules::ImportEffect::default();
            if hide {
                let names = self.module_hide_names(module, &pattern);
                self.hide_names(node, names);
            } else {
                self.import_members(module, &pattern, head, &mut effect);
                // Only the head module's environment is activated. Nested
                // patterns select declarations without activating child modules.
                effect.modules = vec![module];
                let scope = *self.scope_stack.last().expect("import scope");
                for name in &effect.introduced.commands {
                    if let Some(id) = self.scope[scope.get()]
                        .decls
                        .get(name)
                        .and_then(|n| self.decl_resolution.get(n))
                        .copied()
                    {
                        self.scope[scope.get()].hidden.local_commands.remove(&id);
                        self.scope[scope.get()]
                            .hidden
                            .used_local_commands
                            .insert(id);
                    }
                    if let Some(id) = self.scope[scope.get()]
                        .runtime_commands
                        .get(name)
                        .and_then(|id| self.compiler.runtime_commands.get(id))
                        .copied()
                    {
                        self.scope[scope.get()].hidden.runtime_commands.remove(&id);
                        self.scope[scope.get()]
                            .hidden
                            .used_runtime_commands
                            .insert(id);
                    }
                }
                self.import_effects.insert(node, effect);
            }
        } else if hide && pattern.is_empty() {
            let mut names = crate::modules::FrameNames::default();
            if self.find_decl(&name).is_some()
                || self.find_imported_command(&name).is_some()
                || (!self.command_hidden(&name) && self.compiler.find_builtin(&name).is_some())
            {
                names.commands.insert(name.clone());
            }
            if names.commands.is_empty() && self.find_type(&name).is_some() {
                names.types.insert(name.clone());
            }
            self.hide_names(node, names);
        } else {
            self.error(
                "Module is not available; file imports require strict source preparation",
                head,
            );
        }
    }
    fn same_type_binding(&self, name: &[u8], target: NodeId) -> bool {
        let Some(current) = self.find_type(name) else {
            return false;
        };
        if current == target {
            return true;
        }
        if self.compiler.imported_type_aliases.get(name) != Some(&current) {
            return false;
        }
        let Some(engine) = &self.compiler.runtime_context else {
            return false;
        };
        self.modules
            .values()
            .filter_map(|module| module.runtime_id.map(|id| (module, id)))
            .any(|(module, id)| {
                module.exports.type_decls.iter().any(|(export, node)| {
                    *node == target
                        && engine
                            .get_module(id)
                            .type_aliases
                            .get(export)
                            .is_some_and(|id| engine.find_type_alias(name, &[]) == Some(*id))
                })
            })
    }
    fn module_hide_names(
        &mut self,
        module: NodeId,
        pattern: &[NodeId],
    ) -> crate::modules::FrameNames {
        let mut names = crate::modules::FrameNames::default();
        let Some(info) = self.modules.get(&module).cloned() else {
            return names;
        };
        if pattern.is_empty() {
            let mut pending = vec![module];
            let mut locals = std::collections::HashSet::new();
            let mut runtimes = std::collections::HashSet::new();
            let mut types = vec![];
            let mut seen = std::collections::HashSet::new();
            while let Some(module) = pending.pop() {
                if !seen.insert(module) {
                    continue;
                }
                if let Some(info) = self.modules.get(&module) {
                    locals.extend(
                        info.exports
                            .decls
                            .values()
                            .filter_map(|n| self.decl_resolution.get(n))
                            .copied(),
                    );
                    runtimes.extend(
                        info.exports
                            .runtime_commands
                            .values()
                            .filter_map(|b| self.compiler.runtime_commands.get(b))
                            .copied(),
                    );
                    types.extend(
                        info.exports
                            .type_decls
                            .iter()
                            .map(|(n, id)| (n.clone(), *id)),
                    );
                    pending.extend(info.exports.modules.values().copied());
                }
            }
            for scope in &self.scope_stack {
                let frame = &self.scope[scope.get()];
                for (name, target) in &frame.decls {
                    if self
                        .decl_resolution
                        .get(target)
                        .is_some_and(|id| locals.contains(id))
                    {
                        names.commands.insert(name.clone());
                    }
                }
                for (name, target) in &frame.runtime_commands {
                    if self
                        .compiler
                        .runtime_commands
                        .get(target)
                        .is_some_and(|id| runtimes.contains(id))
                    {
                        names.commands.insert(name.clone());
                    }
                }
            }
            for (name, target) in &self.compiler.builtins_map {
                if self
                    .compiler
                    .runtime_commands
                    .get(target)
                    .is_some_and(|id| runtimes.contains(id))
                {
                    names.commands.insert(name.clone());
                }
            }
            for name in info
                .exports
                .decls
                .keys()
                .chain(info.exports.runtime_commands.keys())
            {
                names.commands.insert(if name == b"main" {
                    info.name.clone()
                } else {
                    [info.name.as_slice(), b" ", name].concat()
                });
            }
            for (name, target) in types {
                if self.same_type_binding(&name, target) {
                    names.types.insert(name);
                }
            }
        } else {
            let mut selected = vec![];
            for &part in pattern {
                if let AstNode::List(list) = *self.compiler.get_node(part) {
                    selected.extend(self.compiler.lists[list.get()].items.iter().copied());
                } else {
                    selected.push(part);
                }
            }
            for part in selected {
                let name = crate::modules::text(self.compiler, part);
                if name == b"*" {
                    names.commands.extend(
                        info.exports
                            .decls
                            .keys()
                            .chain(info.exports.runtime_commands.keys())
                            .map(|name| {
                                if name == b"main" {
                                    info.name.clone()
                                } else {
                                    name.clone()
                                }
                            }),
                    );
                    names.types.extend(info.exports.type_decls.keys().cloned());
                } else if info.exports.decls.contains_key(&name)
                    || info.exports.runtime_commands.contains_key(&name)
                {
                    names.commands.insert(if name == b"main" {
                        info.name.clone()
                    } else {
                        [info.name.as_slice(), b" ", name.as_slice()].concat()
                    });
                } else if info.exports.type_decls.contains_key(&name) {
                    names.types.insert(name);
                } else {
                    self.error(
                        "Module does not export a declaration or type with this name",
                        part,
                    );
                }
            }
        }
        names
    }
    fn import_members(
        &mut self,
        module: NodeId,
        pattern: &[NodeId],
        site: NodeId,
        effect: &mut crate::modules::ImportEffect,
    ) {
        let Some(info) = self.modules.get(&module).cloned() else {
            return;
        };
        effect.modules.push(module);
        if pattern.is_empty() {
            let scope = *self.scope_stack.last().expect("import scope");
            for (name, target) in &info.exports.decls {
                let full = if name == b"main" {
                    info.name.clone()
                } else {
                    [info.name.as_slice(), b" ", name].concat()
                };
                self.scope[scope.get()].decls.insert(full.clone(), *target);
                self.scope[scope.get()].hidden.commands.remove(&full);
                effect.introduced.commands.insert(full);
            }
            for (name, target) in &info.exports.runtime_commands {
                let full = if name == b"main" {
                    info.name.clone()
                } else {
                    [info.name.as_slice(), b" ", name].concat()
                };
                self.scope[scope.get()]
                    .runtime_commands
                    .insert(full.clone(), *target);
                self.scope[scope.get()].hidden.commands.remove(&full);
                effect.introduced.commands.insert(full);
            }
            self.scope[scope.get()]
                .modules
                .insert(info.name.clone(), module);
            effect.introduced.modules.insert(info.name.clone());
            if !info.exports.variables.is_empty() {
                let values: nu_protocol::Record = info
                    .exports
                    .variables
                    .iter()
                    .filter_map(|(name, id)| {
                        self.var_resolution
                            .get(id)
                            .and_then(|v| self.constants.get(v))
                            .map(|v| (String::from_utf8_lossy(name).into_owned(), v.clone()))
                    })
                    .collect();
                // The module owns its immutable namespace record. A wildcard
                // can import several submodules at one syntax site, so that
                // site cannot serve as every record's variable identity.
                let var = if let Some(var) = self.var_resolution.get(&module).copied() {
                    var
                } else {
                    let var = VarId::new(self.variables.len());
                    self.variables.push(Variable { is_mutable: false });
                    self.var_resolution.insert(module, var);
                    var
                };
                self.constants.insert(
                    var,
                    nu_protocol::Value::record(values, nu_protocol::Span::unknown()),
                );
                let name = crate::modules::variable_namespace(&info.name);
                self.scope[scope.get()]
                    .variables
                    .insert(name.clone(), module);
                effect.introduced.variables.insert(name);
            }
            return;
        }
        let head = pattern[0];
        let name = crate::modules::text(self.compiler, head);
        if !matches!(
            self.compiler.get_node(head),
            AstNode::Name | AstNode::String | AstNode::RawString | AstNode::List(_)
        ) {
            self.error("Import members must be names, lists, or a wildcard", head);
            return;
        }
        if let AstNode::List(list) = *self.compiler.get_node(head) {
            if pattern.len() > 1 {
                self.error("An import list must be the final pattern member", head);
                return;
            }
            for &member in &self.compiler.lists[list.get()].items {
                self.import_members(module, &[member], member, effect);
            }
            return;
        }
        if pattern.len() > 1 {
            if let Some(sub) = info.exports.modules.get(&name) {
                self.import_members(*sub, &pattern[1..], site, effect);
            } else {
                self.error("Only submodules can have further import members", head);
            }
            return;
        }
        if name == b"*" {
            let mut names: Vec<_> = info
                .exports
                .decls
                .keys()
                .chain(info.exports.runtime_commands.keys())
                .chain(info.exports.variables.keys())
                .chain(info.exports.type_decls.keys())
                .chain(info.exports.modules.keys())
                .cloned()
                .collect();
            names.sort();
            names.dedup();
            for name in names {
                self.import_single(&info, &name, site, effect);
            }
            return;
        }
        if !self.import_single(&info, &name, head, effect) {
            self.error(
                &format!("Module does not export {}", String::from_utf8_lossy(&name)),
                head,
            );
        }
    }
    fn import_single(
        &mut self,
        info: &crate::modules::ModuleInfo,
        name: &[u8],
        site: NodeId,
        effect: &mut crate::modules::ImportEffect,
    ) -> bool {
        let scope = *self.scope_stack.last().expect("import scope");
        let mut found = false;
        let command_name = if name == b"main" {
            info.name.as_slice()
        } else {
            name
        };
        if let Some(id) = info.exports.decls.get(name) {
            let frame = &mut self.scope[scope.get()];
            frame.decls.insert(command_name.to_vec(), *id);
            frame.runtime_commands.remove(command_name);
            frame.hidden.commands.remove(command_name);
            effect.introduced.commands.insert(command_name.to_vec());
            found = true;
        }
        if let Some(id) = info.exports.runtime_commands.get(name) {
            let frame = &mut self.scope[scope.get()];
            frame.runtime_commands.insert(command_name.to_vec(), *id);
            frame.hidden.commands.remove(command_name);
            effect.introduced.commands.insert(command_name.to_vec());
            found = true;
        }
        if let Some(id) = info.exports.variables.get(name) {
            let frame = &mut self.scope[scope.get()];
            frame.variables.insert(name.to_vec(), *id);
            frame.hidden.variables.remove(name);
            effect.introduced.variables.insert(name.to_vec());
            found = true;
        }
        if let Some(id) = info.exports.type_decls.get(name) {
            let frame = &mut self.scope[scope.get()];
            frame.type_decls.insert(name.to_vec(), *id);
            frame.hidden.types.remove(name);
            effect.introduced.types.insert(name.to_vec());
            found = true;
        }
        if let Some(sub) = info.exports.modules.get(name) {
            self.import_members(*sub, &[], site, effect);
            found = true;
        }
        found
    }
    fn hide_names(&mut self, node: NodeId, mut names: crate::modules::FrameNames) {
        // `hide module` hides its commands/types/module, not its constant record.
        names.variables.clear();
        for name in &names.commands {
            if let Some(target) = self.find_imported_command(name).or_else(|| {
                self.compiler
                    .find_builtin(name)
                    .filter(|_| self.find_decl(name).is_none())
            }) {
                if let Some(id) = self.compiler.runtime_commands.get(&target) {
                    names.runtime_commands.insert(*id);
                }
            } else if let Some(target) = self.find_decl(name) {
                names.local_commands.insert(self.decl_resolution[&target]);
            }
        }
        let scope = *self.scope_stack.last().expect("hide scope");
        let frame = &mut self.scope[scope.get()];
        frame.hidden.commands.extend(names.commands.iter().cloned());
        for id in &names.local_commands {
            frame.hidden.used_local_commands.remove(id);
        }
        for id in &names.runtime_commands {
            frame.hidden.used_runtime_commands.remove(id);
        }
        frame
            .hidden
            .local_commands
            .extend(names.local_commands.iter().copied());
        frame
            .hidden
            .runtime_commands
            .extend(names.runtime_commands.iter().copied());
        frame.hidden.types.extend(names.types.iter().cloned()); /* modules remain available for a later use after hide */
        for name in &names.commands {
            if let Some(builtin) = self.compiler.module_builtins.get(name).copied()
                && self
                    .compiler
                    .runtime_commands
                    .get(&builtin)
                    .is_some_and(|id| !names.runtime_commands.contains(id))
            {
                frame.runtime_commands.insert(name.clone(), builtin);
            }
        }
        self.hidden_effects.insert(node, names);
    }

    pub fn resolve(&mut self) {
        if let Some(root) = self.compiler.root {
            self.resolve_node(root);
        }
    }

    pub fn resolve_node(&mut self, node_id: NodeId) {
        self.claim_overlay_declaration(node_id);
        // TODO: Move node_id param to the end, same as in typechecker
        match self.compiler.ast_nodes[node_id.get()] {
            AstNode::Overlay(action) => self.resolve_overlay(node_id, action),
            AstNode::Module { name, block } => self.resolve_module(node_id, name, block),
            AstNode::Use { head, members } => self.resolve_import(node_id, head, members, false),
            AstNode::Hide { head, members } => self.resolve_import(node_id, head, members, true),
            AstNode::Export(inner) => {
                if let Some(inner) = inner {
                    self.resolve_node(inner);
                }
            }
            AstNode::ExportEnv { block } => self.resolve_node(block),
            AstNode::Source { path, env } => {
                self.record_source_directories(node_id);
                self.resolve_node(path);
                if let Some(source) = self.compiler.prepared_sources.get(&node_id) {
                    if env {
                        self.resolve_block(source.root, None);
                    } else {
                        self.resolve_statements(source.root);
                    }
                }
            }
            AstNode::Run {
                path, arguments, ..
            } => {
                self.record_source_directories(node_id);
                self.resolve_node(path);
                let arguments = self.compiler.calls[arguments.get()].parts[1..].to_vec();
                for &argument in &arguments {
                    self.resolve_node(argument);
                }
                if let Some(source) = self.compiler.prepared_sources.get(&node_id) {
                    self.resolve_block(source.root, None);
                    if let Some(main) =
                        crate::source_loading::statements(self.compiler, source.root)
                            .into_iter()
                            .find(|&node| {
                                matches!(self.compiler.get_node(node), AstNode::Def { name, .. }
                            if trim_decl_name(self.compiler.get_span_contents(*name)) == b"main")
                            })
                        && let AstNode::Def { name, .. } = *self.compiler.get_node(main)
                    {
                        let id = self.decl_resolution[&name];
                        let mut resolution = self.resolve_custom_call(id, main, &arguments);
                        resolution.ordered = self.ordered_arguments(&resolution, &arguments);
                        self.call_resolution.insert(node_id, resolution);
                    } else if !arguments.is_empty() {
                        self.error("Script arguments require a def main entry point", node_id);
                    }
                }
            }
            AstNode::Variable => self.resolve_variable(node_id),
            AstNode::RowReference => {
                if let Some(definition) = self.find_variable(b"it") {
                    self.var_resolution
                        .insert(node_id, self.var_resolution[&definition]);
                } else {
                    self.error("Implicit row reference outside a row condition", node_id);
                }
            }
            AstNode::Collect { closure, .. } => {
                if let Some(closure) = closure {
                    self.resolve_node(closure);
                }
            }
            AstNode::Where { predicate } | AstNode::Not(predicate) => self.resolve_node(predicate),
            AstNode::RowCondition { row, block } => {
                self.enter_scope(block);
                self.define_variable(row, false);
                let scope = self.exit_scope();
                self.resolve_block(block, Some(scope));
            }
            AstNode::StringInterp(string_interp_id) => {
                let string_interp = &self.compiler.string_interps[string_interp_id.get()];
                for part in &string_interp.parts {
                    self.resolve_node(*part);
                }
            }
            AstNode::Call(_) | AstNode::PluginUse(_) => {
                if let Some(imports) = self.compiler.prepared_plugin_imports.get(&node_id) {
                    if let Some(scope) = self.scope_stack.last() {
                        self.scope[scope.get()]
                            .runtime_commands
                            .extend(imports.iter().cloned());
                    }
                    return;
                }
                if self.compiler.plugin_use_help.contains_key(&node_id) {
                    return;
                }
                let parts = self.compiler.get_call(node_id).parts.clone();
                if matches!(self.compiler.get_node(node_id), AstNode::PluginUse(_)) {
                    let shadowed = self.find_decl(b"plugin use").is_some()
                        || self
                            .compiler
                            .find_builtin(b"plugin use")
                            .is_some_and(|id| !self.compiler.runtime_keywords.contains(&id));
                    if !shadowed {
                        // Preparation consumes the import; before preparation a
                        // resolver can still bind its constant operand references.
                        for &part in parts.iter().skip(2) {
                            if !matches!(
                                self.compiler.get_node(part),
                                AstNode::FlagLong(_) | AstNode::FlagShort(_)
                            ) {
                                self.resolve_node(part);
                            }
                        }
                        return;
                    }
                }
                self.resolve_call(node_id, &parts)
            }
            AstNode::Block(_) => self.resolve_block(node_id, None),
            AstNode::Closure { params, block } => {
                // making sure the closure parameters and body end up in the same scope frame
                let closure_scope = if let Some(params) = params {
                    self.enter_scope(block);
                    self.resolve_node(params);
                    Some(self.exit_scope())
                } else {
                    None
                };

                self.resolve_block(block, closure_scope);
            }
            AstNode::Def {
                attributes: _,
                name,
                type_params,
                params,
                in_out_types,
                block,
                env: _,
                wrapped: _,
            } => {
                // define the command before the block to enable recursive calls
                if !self.decl_resolution.contains_key(&name) {
                    self.define_custom_decl(name, params, type_params, node_id);
                }
                self.activate_local_command(name);

                // making sure the def parameters and body end up in the same scope frame
                self.enter_scope(block);
                if let Some(type_params) = type_params {
                    let type_params = self.compiler.get_params(type_params);
                    for type_param_id in &type_params.nodes {
                        self.define_type_decl(*type_param_id, TypeDecl::Param(*type_param_id));
                    }
                }
                self.resolve_node(params);
                if let Some(in_out_types) = in_out_types {
                    self.resolve_node(in_out_types);
                }
                let def_scope = self.exit_scope();

                self.resolve_block(block, Some(def_scope));
            }
            AstNode::Alias { new_name, old_name } => {
                if !self.decl_resolution.contains_key(&new_name) {
                    self.define_decl(new_name, node_id);
                }
                self.activate_local_command(new_name);
                self.validate_alias_cycle(self.decl_resolution[&new_name], node_id);
                for &part in self.compiler.get_call(old_name).parts.iter().skip(1) {
                    self.resolve_node(part);
                }
                // Resolve the fixed prefix independently of the arguments supplied
                // by later calls. Missing required operands are expected here.
                let call = self.compiler.get_call(old_name);
                let parts = call.parts.clone();
                let caret = call.has_caret;
                let errors = self.errors.len();
                self.resolve_call_parts(
                    old_name,
                    &parts,
                    caret,
                    &mut vec![self.decl_resolution[&new_name]],
                );
                let suffix = self.errors.split_off(errors);
                self.errors.extend(suffix.into_iter().filter(|e| {
                    e.message != "too less arguments provided"
                        && !e.message.starts_with("required flag ")
                }));
            }
            AstNode::Extern { name, params } => {
                if !self.decl_resolution.contains_key(&name) {
                    self.define_custom_decl(name, params, None, node_id);
                }
                self.activate_local_command(name);
                self.enter_scope(node_id);
                self.resolve_node(params);
                self.exit_scope();
            }
            AstNode::Params(_) => {
                let params = self.compiler.get_params(node_id);
                for param in &params.nodes {
                    let completion = match self.compiler.get_node(*param) {
                        AstNode::PosParam {
                            custom_completion, ..
                        }
                        | AstNode::FlagParam {
                            custom_completion, ..
                        }
                        | AstNode::RestParam {
                            custom_completion, ..
                        } => *custom_completion,
                        _ => None,
                    };
                    if let Some(completion) = completion {
                        let name = trim_decl_name(self.compiler.get_span_contents(completion));
                        if let Some(id) = self.find_imported_command(name) {
                            self.call_resolution
                                .insert(completion, CallResolution::new(Decl::Builtin(id)));
                        } else if let Some(decl_name) = self.find_decl(name) {
                            self.decl_resolution
                                .insert(completion, self.decl_resolution[&decl_name]);
                        } else if self.compiler.find_builtin(name).is_none() {
                            self.error("Unknown parameter completion command", completion);
                        }
                    }
                    match self.compiler.ast_nodes[param.get()] {
                        AstNode::PosParam {
                            name,
                            ty,
                            custom_completion: _,
                            default,
                            is_optional: _,
                        } => {
                            if let Some(default) = default {
                                self.resolve_node(default);
                            }
                            self.define_variable(name, false);
                            if let Some(ty) = ty {
                                self.resolve_node(ty);
                            }
                        }
                        AstNode::RestParam { name, ty, .. } => {
                            self.define_variable(name, false);
                            if let Some(ty) = ty {
                                self.resolve_node(ty);
                            }
                        }
                        AstNode::FlagParam {
                            long, ty, default, ..
                        } => {
                            if let Some(ty) = ty {
                                self.resolve_node(ty);
                            }
                            if let Some(default) = default {
                                self.resolve_node(default);
                            }
                            let AstNode::FlagLong(name) = self.compiler.ast_nodes[long.get()]
                            else {
                                unreachable!()
                            };
                            self.define_flag_variable(name);
                        }
                        AstNode::SwitchFlagParam { long, .. } => {
                            let AstNode::FlagLong(long) = self.compiler.ast_nodes[long.get()]
                            else {
                                panic!(
                                    "internal error: switch flag's long name is not a long flag"
                                );
                            };
                            self.define_flag_variable(long);
                        }
                        _ => panic!("param is not a param"),
                    }
                }
            }
            AstNode::Let {
                variable_name,
                ty,
                initializer,
                is_mutable,
            } => {
                if let Some(ty) = ty {
                    self.resolve_node(ty);
                }
                self.resolve_node(initializer);
                self.define_variable(variable_name, is_mutable)
            }
            AstNode::Const {
                variable_name,
                ty,
                initializer,
            } => {
                if matches!(
                    trim_var_name(self.compiler.get_span_contents(variable_name)),
                    b"in" | b"env" | b"nu"
                ) {
                    self.error(
                        "Reserved variables cannot be constant declaration names",
                        variable_name,
                    );
                }
                if let Some(ty) = ty {
                    self.resolve_node(ty);
                }
                self.resolve_node(initializer);
                let value = crate::const_eval::evaluate(
                    self.compiler,
                    initializer,
                    &self.var_resolution,
                    &self.constants,
                    &self.call_resolution,
                );
                self.define_variable(variable_name, false);
                match value {
                    Ok(value) => {
                        self.constants
                            .insert(self.var_resolution[&variable_name], value);
                    }
                    Err(error) => self.errors.push(error),
                }
            }
            AstNode::TypeAlias { name, ty } => {
                // Bind the RHS before declaring the new name. This captures a
                // previous same-name alias and rejects forward/self references.
                let previous = self
                    .resolving_alias
                    .replace(self.compiler.get_span_contents(name).to_vec());
                self.resolve_node(ty);
                self.resolving_alias = previous;
                self.define_type_decl(name, TypeDecl::Alias(ty));
            }
            AstNode::While { condition, block } => {
                self.resolve_node(condition);
                self.resolve_node(block);
            }
            AstNode::For {
                variable,
                range,
                block,
            } => {
                // making sure the for loop variable and body end up in the same scope frame
                self.enter_scope(block);
                self.define_variable(variable, false);
                let for_body_scope = self.exit_scope();

                self.resolve_node(range);

                self.resolve_block(block, Some(for_body_scope));
            }
            AstNode::Loop { block } => {
                self.resolve_node(block);
            }
            AstNode::BinaryOp { lhs, op: _, rhs } => {
                self.resolve_node(lhs);
                self.resolve_node(rhs);
            }
            AstNode::Range { lhs, rhs } => {
                self.resolve_node(lhs);
                self.resolve_node(rhs);
            }
            AstNode::List(_) => {
                for node in &self.compiler.get_list(node_id).items {
                    self.resolve_node(*node);
                }
            }
            AstNode::Table(_) => {
                let table = self.compiler.get_table(node_id);
                self.resolve_node(table.header);
                for col in &table.cols {
                    for row in col {
                        self.resolve_node(*row);
                    }
                }
            }
            AstNode::Record(_) => {
                for (key, val) in &self.compiler.get_record(node_id).pairs {
                    self.resolve_node(*key);
                    self.resolve_node(*val);
                }
            }
            AstNode::MemberAccess { target, field } => {
                self.resolve_node(target);
                self.resolve_node(field);
            }
            AstNode::If {
                condition,
                then_block,
                else_block,
            } => {
                self.resolve_node(condition);
                self.resolve_node(then_block);
                if let Some(block) = else_block {
                    self.resolve_node(block);
                }
            }
            AstNode::Try {
                try_block,
                catch_block,
                finally_block,
            } => {
                self.resolve_node(try_block);
                if let Some(block) = catch_block {
                    self.resolve_node(block);
                }
                if let Some(block) = finally_block {
                    self.resolve_node(block);
                }
            }
            AstNode::Match(_) => {
                let matched = self.compiler.get_match(node_id);
                self.resolve_node(matched.target);
                for &(pattern, body) in &matched.match_arms {
                    self.enter_scope(pattern);
                    self.resolve_pattern(pattern);
                    self.resolve_node(body);
                    self.exit_scope();
                }
            }
            AstNode::Statement(node)
            | AstNode::Spread(node)
            | AstNode::Return(Some(node))
            | AstNode::Exit {
                code: Some(node), ..
            } => self.resolve_node(node),
            AstNode::Type { name, args, .. } => {
                self.resolve_type(name);
                if let Some(args) = args {
                    self.resolve_node(args);
                }
            }
            AstNode::RecordType { fields, .. } | AstNode::TableType { fields, .. } => {
                let fields = self.compiler.get_params(fields);
                for field in &fields.nodes {
                    // TODO: handle default.
                    if let AstNode::PosParam { ty: Some(ty), .. } = self.compiler.get_node(*field) {
                        self.resolve_node(*ty);
                    }
                }
            }
            AstNode::TypeArgs(_) => {
                for arg in &self.compiler.get_type_args(node_id).args {
                    self.resolve_node(*arg);
                }
            }
            AstNode::InOutTypes(_) => {
                for in_out_ty in &self.compiler.get_in_out_types(node_id).nodes {
                    self.resolve_node(*in_out_ty);
                }
            }
            AstNode::InOutType(in_ty, out_ty) => {
                self.resolve_node(in_ty);
                self.resolve_node(out_ty);
            }
            AstNode::PipeElement { expr, redirection } => {
                self.resolve_node(expr);
                if let Some(redirection) = redirection {
                    self.resolve_node(redirection);
                }
            }
            AstNode::OutRedirect { target, .. }
            | AstNode::ErrRedirect { target, .. }
            | AstNode::OutErrRedirect { target, .. } => self.resolve_node(target),
            AstNode::Pipeline(pipeline_id) => self.resolve_pipeline(pipeline_id),
            AstNode::PosParam { .. } => (/* seems unused for now */),
            AstNode::NamedValue { .. } => (/* seems unused for now */),
            // All remaining matches do not contain NodeId => there is nothing to resolve
            _ => (),
        }
    }

    fn resolve_pattern(&mut self, node: NodeId) {
        match self.compiler.get_node(node) {
            AstNode::Variable => {
                let name = trim_var_name(self.compiler.get_span_contents(node));
                if matches!(name, b"in" | b"env" | b"nu") {
                    self.error("Reserved variables cannot be bound by match patterns", node);
                } else if self.scope[self.scope_stack.last().expect("pattern scope").get()]
                    .variables
                    .contains_key(name)
                {
                    self.error("Duplicate variable binding in match pattern", node);
                } else {
                    self.define_variable(node, false);
                }
            }
            AstNode::List(id) => {
                for &item in &self.compiler.lists[id.get()].items {
                    self.resolve_pattern(item);
                }
            }
            AstNode::Record(id) => {
                for &(_, value) in &self.compiler.records[id.get()].pairs {
                    self.resolve_pattern(value);
                }
            }
            AstNode::Range { .. }
            | AstNode::Int
            | AstNode::Float
            | AstNode::True
            | AstNode::False
            | AstNode::Null
            | AstNode::Name
            | AstNode::String
            | AstNode::RawString => (),
            _ => self.error("Unsupported match pattern", node),
        }
    }

    pub fn resolve_pipeline(&mut self, pipeline_id: PipelineId) {
        let pipeline = &self.compiler.pipelines[pipeline_id.get()];

        for exp in pipeline.get_expressions() {
            self.resolve_node(*exp)
        }
    }

    // Note that the unbound_node_id means `type` unbound.
    pub fn resolve_variable(&mut self, unbound_node_id: NodeId) {
        if self.var_resolution.contains_key(&unbound_node_id) {
            return;
        }
        let var_name = trim_var_name(self.compiler.get_span_contents(unbound_node_id));

        if matches!(var_name, b"in" | b"env" | b"nu") {
            return;
        }
        if let Some(node_id) = self.find_variable(var_name) {
            let var_id = self
                .var_resolution
                .get(&node_id)
                .expect("internal error: missing resolved variable");

            self.var_resolution.insert(unbound_node_id, *var_id);
        } else {
            self.error(
                &format!("variable `{}` not found", String::from_utf8_lossy(var_name)),
                unbound_node_id,
            );
        }
    }

    pub(crate) fn error(&mut self, message: &str, node_id: NodeId) {
        self.errors.push(SourceError {
            message: message.to_string(),
            node_id,
            severity: Severity::Error,
        })
    }

    pub fn resolve_type(&mut self, unbound_node_id: NodeId) {
        let type_name = self.compiler.get_span_contents(unbound_node_id);

        match type_name {
            b"any" | b"list" | b"bool" | b"closure" | b"float" | b"int" | b"nothing"
            | b"number" | b"string" | b"oneof" | b"range" => return,
            _ => {}
        }

        if let Some(node_id) = self.find_type(type_name) {
            let type_id = self
                .type_resolution
                .get(&node_id)
                .expect("internal error: missing resolved type");

            self.type_resolution.insert(unbound_node_id, *type_id);
        } else {
            if self.resolving_alias.as_deref() == Some(type_name) {
                self.error(
                    "Cyclic type alias: a type cannot refer to itself",
                    unbound_node_id,
                );
                return;
            }
            self.error(
                &format!("type `{}` not found", String::from_utf8_lossy(type_name)),
                unbound_node_id,
            );
        }
    }

    pub fn resolve_call(&mut self, node: NodeId, parts: &[NodeId]) {
        self.resolve_call_parts(
            node,
            parts,
            self.compiler.get_call(node).has_caret,
            &mut vec![],
        );
    }

    fn resolve_call_parts(
        &mut self,
        node: NodeId,
        parts: &[NodeId],
        caret: bool,
        aliases: &mut Vec<DeclId>,
    ) {
        let mut head_parts = 1;
        if !caret {
            for (length, name) in command_head_candidates(self.compiler, parts) {
                let n = length - 1;
                let resolution = if let Some(id) = self.find_imported_command(name.as_bytes()) {
                    Some(self.resolve_builtin_call(id, node, &parts[n + 1..]))
                } else if let Some(decl_name) = self.find_decl(name.as_bytes()) {
                    let id = self.decl_resolution[&decl_name];
                    let declaration = self.decl_nodes[id.get()];
                    if let AstNode::Alias { old_name, .. } = self.compiler.get_node(declaration) {
                        if aliases.contains(&id) {
                            self.error("Alias expansion cycle", node);
                            return;
                        }
                        let template = self.compiler.get_call(*old_name);
                        let mut expanded = template.parts.clone();
                        expanded.extend_from_slice(&parts[n + 1..]);
                        for &arg in &parts[n + 1..] {
                            self.resolve_node(arg);
                        }
                        let alias_scope = self
                            .alias_scopes
                            .get(&id)
                            .cloned()
                            .unwrap_or_else(|| self.scope_stack.clone());
                        let caller_scope = std::mem::replace(&mut self.scope_stack, alias_scope);
                        aliases.push(id);
                        self.resolve_call_parts(node, &expanded, template.has_caret, aliases);
                        aliases.pop();
                        self.scope_stack = caller_scope;
                        return;
                    }
                    let mut resolution = self.resolve_custom_call(id, declaration, &parts[n + 1..]);
                    resolution.external =
                        matches!(self.compiler.get_node(declaration), AstNode::Extern { .. });
                    Some(resolution)
                } else {
                    (!self.command_hidden(name.as_bytes()))
                        .then(|| self.runtime_builtin(name.as_bytes()))
                        .flatten()
                        .map(|id| self.resolve_builtin_call(id, node, &parts[n + 1..]))
                };
                if let Some(mut resolution) = resolution {
                    head_parts = n + 1;
                    resolution.head_parts = head_parts;
                    resolution.ordered = self.ordered_arguments(&resolution, &parts[head_parts..]);
                    resolution.expanded_parts = Some(parts.to_vec());
                    self.call_resolution.insert(node, resolution);
                    break;
                }
            }
        }
        if !self.call_resolution.contains_key(&node) && !aliases.is_empty() {
            let mut resolution = CallResolution::new(Decl::Builtin(crate::id::BuiltinId::ZERO));
            resolution.external = true;
            resolution.expanded_parts = Some(parts.to_vec());
            self.call_resolution.insert(node, resolution);
        }
        if aliases.is_empty() {
            for part in &parts[head_parts..] {
                self.resolve_node(*part);
            }
        }
    }

    fn validate_alias_cycle(&mut self, start: DeclId, node: NodeId) {
        let mut seen = std::collections::HashSet::new();
        let mut current = start;
        loop {
            if !seen.insert(current) {
                self.error("Alias expansion cycle", node);
                return;
            }
            let AstNode::Alias { old_name, .. } =
                self.compiler.get_node(self.decl_nodes[current.get()])
            else {
                return;
            };
            let call = self.compiler.get_call(*old_name);
            if call.has_caret {
                return;
            }
            let words = call
                .parts
                .iter()
                .take_while(|p| matches!(self.compiler.get_node(**p), AstNode::Name))
                .count();
            let scope = self
                .alias_scopes
                .get(&current)
                .cloned()
                .unwrap_or_else(|| self.scope_stack.clone());
            let caller = std::mem::replace(&mut self.scope_stack, scope);
            let target = (1..=words).rev().find_map(|n| {
                let name = call.parts[..n]
                    .iter()
                    .map(|p| self.compiler.node_as_str(*p))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.find_decl(name.as_bytes())
                    .map(|name| self.decl_resolution[&name])
            });
            self.scope_stack = caller;
            let Some(target) = target else { return };
            if !matches!(
                self.compiler.get_node(self.decl_nodes[target.get()]),
                AstNode::Alias { .. }
            ) {
                return;
            }
            current = target;
        }
    }

    fn ordered_arguments(&self, resolution: &CallResolution, args: &[NodeId]) -> Vec<OrderedArg> {
        let flags: Vec<(String, Option<char>, bool, ResolvedParam)> = match resolution.decl_id {
            Decl::Builtin(id) => self.compiler.builtins[id.get()]
                .signature()
                .named
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    (
                        f.long.clone(),
                        f.short,
                        f.arg.is_some(),
                        ResolvedParam::Builtin(i),
                    )
                })
                .collect(),
            Decl::Custom(id) => match &self.decls[id.get()].info {
                DeclarationInfo::Custom(info) => info
                    .flags
                    .iter()
                    .map(|f| {
                        (
                            String::from_utf8_lossy(&f.long).into_owned(),
                            f.short,
                            true,
                            ResolvedParam::Custom(f.param),
                        )
                    })
                    .chain(info.switch_flags.iter().map(|f| {
                        (
                            String::from_utf8_lossy(&f.long).into_owned(),
                            f.short,
                            false,
                            ResolvedParam::Custom(f.param),
                        )
                    }))
                    .collect(),
                _ => vec![],
            },
        };
        let mut result = vec![];
        let mut i = 0;
        while let Some(&arg) = args.get(i) {
            let ast = self.compiler.get_node(arg);
            let flag_names: Vec<&(String, Option<char>, bool, ResolvedParam)> = match ast {
                AstNode::FlagLong(name) => flags
                    .iter()
                    .filter(|f| f.0.as_bytes() == self.compiler.get_span_contents(*name))
                    .collect(),
                AstNode::FlagShort(name) | AstNode::FlagShortGroup(name) => self
                    .compiler
                    .node_as_str(*name)
                    .chars()
                    .filter_map(|ch| flags.iter().find(|f| f.1 == Some(ch)))
                    .collect(),
                _ => vec![],
            };
            if !flag_names.is_empty() {
                for flag in flag_names {
                    let value = if flag.2 {
                        i += 1;
                        args.get(i).copied()
                    } else {
                        None
                    };
                    let attached = value.is_some_and(|v| {
                        self.compiler.spans[v.get()].start == self.compiler.spans[arg.get()].end + 1
                            && self.compiler.source.get(self.compiler.spans[arg.get()].end)
                                == Some(&b'=')
                    });
                    result.push(OrderedArg::Named {
                        source: arg,
                        name: flag.0.clone(),
                        short: flag.1,
                        value,
                        attached,
                        binding: Some(flag.3.clone()),
                    });
                }
            } else {
                let binding = resolution.resolved.iter().find_map(|r| match r {
                    ResolvedArg::RequiedPosParam { param, value } if *value == arg => {
                        Some(param.clone())
                    }
                    ResolvedArg::OptionalPosParam {
                        param,
                        value: Some(value),
                    } if *value == arg => Some(param.clone()),
                    ResolvedArg::RestParam { param, values } if values.contains(&arg) => {
                        Some(param.clone())
                    }
                    _ => None,
                });
                result.push(match ast {
                    AstNode::Spread(value) => OrderedArg::Spread {
                        value: *value,
                        binding,
                    },
                    _ => OrderedArg::Positional {
                        value: arg,
                        binding,
                    },
                });
            }
            i += 1;
        }
        result
    }

    fn resolve_custom_call(
        &mut self,
        decl_id: DeclId,
        decl_node_id: NodeId,
        args: &[NodeId],
    ) -> CallResolution {
        let call_id = Decl::Custom(decl_id);
        let mut custom_info = match &self.decls[decl_id.get()].info {
            DeclarationInfo::Custom(custom_info) => custom_info.clone(),
            DeclarationInfo::Default => panic!("internal error: decl is not a custom decl"),
        };

        let wrapped = matches!(
            self.compiler.get_node(decl_node_id),
            AstNode::Def { wrapped: true, .. }
        );
        let mut resolved_args = vec![];

        let mut required_index = 0;
        let mut optional_index = 0;

        let args_len = args.len();
        let mut args_index = 0;
        let mut rest_args = vec![];
        while args_index < args_len {
            let arg_node_id = args[args_index];
            let arg = self.compiler.ast_nodes[arg_node_id.get()];
            let known_flag = match arg {
                AstNode::FlagLong(name) => {
                    custom_info
                        .flags
                        .iter()
                        .any(|f| f.long == self.compiler.get_span_contents(name))
                        || custom_info
                            .switch_flags
                            .iter()
                            .any(|f| f.long == self.compiler.get_span_contents(name))
                }
                AstNode::FlagShort(name) | AstNode::FlagShortGroup(name) => {
                    self.compiler.node_as_str(name).chars().all(|c| {
                        custom_info.flags.iter().any(|f| f.short == Some(c))
                            || custom_info.switch_flags.iter().any(|f| f.short == Some(c))
                    })
                }
                _ => true,
            };
            if wrapped && !known_flag && custom_info.rest_param.is_some() {
                rest_args.push(arg_node_id);
                args_index += 1;
                continue;
            }
            match arg {
                AstNode::FlagLong(flag_name) => {
                    let name = self.compiler.get_span_contents(flag_name).to_vec();
                    // is it a switch or a flag with a value?
                    match custom_info
                        .switch_flags
                        .iter()
                        .position(|flag| flag.long == name)
                    {
                        Some(index) => {
                            let flag = custom_info.switch_flags.remove(index);
                            resolved_args.push(ResolvedArg::SwitchFlagParam {
                                param: ResolvedParam::Custom(flag.param),
                                is_on: true,
                            });
                        }
                        None => match custom_info.flags.iter().position(|flag| flag.long == name) {
                            Some(index) => {
                                let flag = custom_info.flags.remove(index);
                                args_index += 1;
                                if args_index < args_len {
                                    let value_node_id = args[args_index];
                                    resolved_args.push(ResolvedArg::FlagParam {
                                        param: ResolvedParam::Custom(flag.param),
                                        value: Some(value_node_id),
                                    });
                                } else {
                                    self.error(
                                        &format!(
                                            "flag `{}` requires a value, but none was provided",
                                            String::from_utf8_lossy(&name)
                                        ),
                                        flag_name,
                                    );
                                }
                            }
                            None => {
                                self.error(
                                    &format!(
                                        "flag `{}` not found in command",
                                        String::from_utf8_lossy(&name)
                                    ),
                                    flag_name,
                                );
                            }
                        },
                    }
                }
                AstNode::FlagShort(flag_name) => {
                    let name = self.compiler.get_span_contents(flag_name).to_vec();
                    let short_name = std::str::from_utf8(&name)
                        .expect("the contents is a valid utf8 string")
                        .chars()
                        .next()
                        .expect("the contents is not empty");
                    // is it a switch or a flag with a value?
                    match custom_info
                        .switch_flags
                        .iter()
                        .position(|flag| flag.short == Some(short_name))
                    {
                        Some(index) => {
                            let flag = custom_info.switch_flags.remove(index);
                            resolved_args.push(ResolvedArg::SwitchFlagParam {
                                param: ResolvedParam::Custom(flag.param),
                                is_on: true,
                            });
                        }
                        None => match custom_info
                            .flags
                            .iter()
                            .position(|flag| flag.short == Some(short_name))
                        {
                            Some(index) => {
                                let flag = custom_info.flags.remove(index);
                                args_index += 1;
                                if args_index < args_len {
                                    let value_node_id = args[args_index];
                                    resolved_args.push(ResolvedArg::FlagParam {
                                        param: ResolvedParam::Custom(flag.param),
                                        value: Some(value_node_id),
                                    });
                                } else {
                                    self.error(
                                        &format!(
                                            "flag `{}` requires a value, but none was provided",
                                            String::from_utf8_lossy(&name)
                                        ),
                                        flag_name,
                                    );
                                }
                            }
                            None => {
                                self.error(
                                    &format!(
                                        "flag `{}` not found in command",
                                        String::from_utf8_lossy(&name)
                                    ),
                                    flag_name,
                                );
                            }
                        },
                    }
                }
                AstNode::FlagShortGroup(flag_names) => {
                    let flag_names =
                        String::from_utf8_lossy(self.compiler.get_span_contents(flag_names));
                    for one_flag in flag_names.chars() {
                        match custom_info
                            .switch_flags
                            .iter()
                            .position(|flag| flag.short == Some(one_flag))
                        {
                            Some(index) => {
                                let flag = custom_info.switch_flags.remove(index);
                                resolved_args.push(ResolvedArg::SwitchFlagParam {
                                    param: ResolvedParam::Custom(flag.param),
                                    is_on: true,
                                })
                            }
                            None => {
                                self.error(
                                    &format!("flag `{}` not found in command", one_flag),
                                    arg_node_id,
                                );
                            }
                        }
                    }
                }
                _ => {
                    if required_index < custom_info.required.len() {
                        let param = custom_info.required[required_index];
                        resolved_args.push(ResolvedArg::RequiedPosParam {
                            param: ResolvedParam::Custom(param),
                            value: arg_node_id,
                        });
                        required_index += 1;
                    } else if optional_index < custom_info.optional.len() {
                        let param = custom_info.optional[optional_index];
                        resolved_args.push(ResolvedArg::OptionalPosParam {
                            param: ResolvedParam::Custom(param),
                            value: Some(arg_node_id),
                        });
                        optional_index += 1;
                    } else if custom_info.rest_param.is_some() {
                        rest_args.push(arg_node_id);
                    } else {
                        self.error("too much argumnets provided", arg_node_id);
                    }
                }
            }
            args_index += 1;
        }
        if required_index < custom_info.required.len() {
            self.error("too less arguments provided", decl_node_id);
        } else {
            for param in custom_info.optional.into_iter().skip(optional_index) {
                resolved_args.push(ResolvedArg::OptionalPosParam {
                    param: ResolvedParam::Custom(param),
                    value: None,
                })
            }
            if let Some(param) = custom_info.rest_param {
                resolved_args.push(ResolvedArg::RestParam {
                    param: ResolvedParam::Custom(param),
                    values: rest_args,
                })
            }
        }
        CallResolution {
            decl_id: call_id,
            resolved: resolved_args,
            head_parts: 1,
            ordered: vec![],
            expanded_parts: None,
            external: false,
        }
    }

    fn resolve_builtin_call(
        &mut self,
        builtin_id: BuiltinId,
        call_node_id: NodeId,
        args: &[NodeId],
    ) -> CallResolution {
        let signature = self.compiler.builtins[builtin_id.get()].signature();
        let mut resolved_args = vec![];
        let mut seen_named = vec![false; signature.named.len()];
        let mut required_index = 0;
        let mut optional_index = 0;
        let mut rest_args = vec![];
        let mut args_index = 0;

        while args_index < args.len() {
            let arg_node_id = args[args_index];
            match self.compiler.ast_nodes[arg_node_id.get()] {
                AstNode::FlagLong(flag_name) => {
                    let name = self.compiler.get_span_contents(flag_name);
                    let flag_index = std::str::from_utf8(name).ok().and_then(|name| {
                        signature
                            .named
                            .iter()
                            .enumerate()
                            .position(|(index, flag)| !seen_named[index] && flag.long == name)
                    });

                    if let Some(flag_index) = flag_index {
                        let flag = &signature.named[flag_index];
                        seen_named[flag_index] = true;
                        if flag.arg.is_some() {
                            args_index += 1;
                            if let Some(&value) = args.get(args_index) {
                                resolved_args.push(ResolvedArg::FlagParam {
                                    param: ResolvedParam::Builtin(flag_index),
                                    value: Some(value),
                                });
                            } else {
                                self.error(
                                    &format!(
                                        "flag `{}` requires a value, but none was provided",
                                        String::from_utf8_lossy(name)
                                    ),
                                    flag_name,
                                );
                            }
                        } else {
                            resolved_args.push(ResolvedArg::SwitchFlagParam {
                                param: ResolvedParam::Builtin(flag_index),
                                is_on: true,
                            });
                        }
                    } else {
                        self.error(
                            &format!(
                                "flag `{}` not found in command",
                                String::from_utf8_lossy(name)
                            ),
                            flag_name,
                        );
                    }
                }
                AstNode::FlagShort(flag_name) => {
                    let name = self.compiler.get_span_contents(flag_name);
                    let short_name = std::str::from_utf8(name)
                        .expect("the contents is a valid utf8 string")
                        .chars()
                        .next()
                        .expect("the contents is not empty");
                    let flag_index =
                        signature
                            .named
                            .iter()
                            .enumerate()
                            .position(|(index, flag)| {
                                !seen_named[index] && flag.short == Some(short_name)
                            });

                    if let Some(flag_index) = flag_index {
                        let flag = &signature.named[flag_index];
                        seen_named[flag_index] = true;
                        if flag.arg.is_some() {
                            args_index += 1;
                            if let Some(&value) = args.get(args_index) {
                                resolved_args.push(ResolvedArg::FlagParam {
                                    param: ResolvedParam::Builtin(flag_index),
                                    value: Some(value),
                                });
                            } else {
                                self.error(
                                    &format!(
                                        "flag `{}` requires a value, but none was provided",
                                        String::from_utf8_lossy(name)
                                    ),
                                    flag_name,
                                );
                            }
                        } else {
                            resolved_args.push(ResolvedArg::SwitchFlagParam {
                                param: ResolvedParam::Builtin(flag_index),
                                is_on: true,
                            });
                        }
                    } else {
                        self.error(
                            &format!(
                                "flag `{}` not found in command",
                                String::from_utf8_lossy(name)
                            ),
                            flag_name,
                        );
                    }
                }
                AstNode::FlagShortGroup(flag_names) => {
                    let flag_names =
                        String::from_utf8_lossy(self.compiler.get_span_contents(flag_names));
                    for one_flag in flag_names.chars() {
                        let flag_index =
                            signature
                                .named
                                .iter()
                                .enumerate()
                                .position(|(index, flag)| {
                                    !seen_named[index] && flag.short == Some(one_flag)
                                });
                        match flag_index {
                            Some(flag_index) if signature.named[flag_index].arg.is_none() => {
                                seen_named[flag_index] = true;
                                resolved_args.push(ResolvedArg::SwitchFlagParam {
                                    param: ResolvedParam::Builtin(flag_index),
                                    is_on: true,
                                });
                            }
                            _ => {
                                self.error(
                                    &format!("flag `{one_flag}` not found in command"),
                                    arg_node_id,
                                );
                            }
                        }
                    }
                }
                _ => self.resolve_builtin_positional(
                    &signature,
                    arg_node_id,
                    &mut required_index,
                    &mut optional_index,
                    &mut rest_args,
                    &mut resolved_args,
                ),
            }
            args_index += 1;
        }

        if required_index < signature.required_positional.len() {
            self.error("too less arguments provided", call_node_id);
        } else {
            for param in optional_index..signature.optional_positional.len() {
                resolved_args.push(ResolvedArg::OptionalPosParam {
                    param: ResolvedParam::Builtin(param),
                    value: None,
                });
            }
            if signature.rest_positional.is_some() {
                resolved_args.push(ResolvedArg::RestParam {
                    param: ResolvedParam::Builtin(0),
                    values: rest_args,
                });
            }
        }

        for (param, flag) in signature.named.iter().enumerate() {
            if flag.required && !seen_named[param] {
                self.error(
                    &format!("required flag `{}` was not provided", flag.long),
                    call_node_id,
                );
            }
        }

        CallResolution {
            decl_id: Decl::Builtin(builtin_id),
            resolved: resolved_args,
            head_parts: 1,
            ordered: vec![],
            expanded_parts: None,
            external: false,
        }
    }

    fn resolve_builtin_positional(
        &mut self,
        signature: &crate::protocol::Signature,
        value: NodeId,
        required_index: &mut usize,
        optional_index: &mut usize,
        rest_args: &mut Vec<NodeId>,
        resolved_args: &mut Vec<ResolvedArg>,
    ) {
        if *required_index < signature.required_positional.len() {
            resolved_args.push(ResolvedArg::RequiedPosParam {
                param: ResolvedParam::Builtin(*required_index),
                value,
            });
            *required_index += 1;
        } else if *optional_index < signature.optional_positional.len() {
            resolved_args.push(ResolvedArg::OptionalPosParam {
                param: ResolvedParam::Builtin(*optional_index),
                value: Some(value),
            });
            *optional_index += 1;
        } else if signature.rest_positional.is_some() {
            rest_args.push(value);
        } else {
            self.error("too much argumnets provided", value);
        }
    }

    pub fn resolve_block(&mut self, node_id: NodeId, reused_scope: Option<ScopeId>) {
        if let Some(scope_id) = reused_scope {
            self.enter_existing_scope(scope_id);
        } else {
            self.enter_scope(node_id);
        }
        self.resolve_statements(node_id);
        self.exit_scope();
    }

    fn resolve_statements(&mut self, node_id: NodeId) {
        let original = self.compiler.get_block(node_id).nodes.clone();
        let nodes: Vec<_> = original
            .iter()
            .map(|node| crate::modules::declaration(self.compiler, *node))
            .collect();

        let mut names = std::collections::HashSet::new();
        for &inner in &nodes {
            let name = match self.compiler.get_node(inner) {
                AstNode::Def { name, .. } | AstNode::Extern { name, .. } => Some(*name),
                AstNode::Alias { new_name, .. } => Some(*new_name),
                _ => None,
            };
            if let Some(name) = name
                && !names.insert(trim_decl_name(self.compiler.get_span_contents(name)).to_vec())
            {
                self.error("Duplicate command declaration in the same scope", name);
            }
            if let Some(name) = name
                && crate::keywords::reserved_command_name(trim_decl_name(
                    self.compiler.get_span_contents(name),
                ))
            {
                self.error(
                    "A reserved syntax keyword cannot be a command declaration name",
                    name,
                );
            }
            match self.compiler.get_node(inner) {
                AstNode::Def {
                    name,
                    params,
                    type_params,
                    ..
                } => self.define_custom_decl(*name, *params, *type_params, inner),
                AstNode::Extern { name, params } => {
                    self.define_custom_decl(*name, *params, None, inner)
                }
                AstNode::Alias { new_name, .. } => {
                    self.define_decl(*new_name, inner);
                    self.alias_scopes
                        .insert(self.decl_resolution[new_name], self.scope_stack.clone());
                }
                _ => (),
            }
        }
        if Some(node_id) == self.compiler.root
            && (self
                .compiler
                .ast_nodes
                .iter()
                .any(|n| matches!(n, AstNode::Overlay(_)))
                || self
                    .compiler
                    .imported_overlays
                    .as_ref()
                    .is_some_and(|s| s.overlays.len() > 1))
        {
            self.ensure_overlay_context();
        }
        for inner_node_id in &original {
            self.resolve_node(*inner_node_id);
        }
    }

    /// Enter an existing scope frame, e.g., a block or a closure
    pub fn enter_existing_scope(&mut self, scope_id: ScopeId) {
        self.scope_stack.push(scope_id);
    }

    /// Enter a new scope frame, e.g., a block or a closure
    pub fn enter_scope(&mut self, node_id: NodeId) {
        let mut frame = Frame::new(FrameType::Scope, node_id);
        frame.parent = self.scope_stack.last().copied();
        self.scope.push(frame);
        self.scope_stack.push(ScopeId::new(self.scope.len() - 1));
    }

    /// Exit a scope frame, e.g., when reaching the end of a block or a closure
    ///
    /// When exiting a scope frame, all overlays (and corresponding light frames) are removed along
    /// with the removed frame.
    pub fn exit_scope(&mut self) -> ScopeId {
        match self
            .scope_stack
            .iter()
            .rposition(|scope_id| self.scope[scope_id.get()].frame_type == FrameType::Scope)
        {
            None => panic!("internal error: no scope frame to exit"),
            Some(pos) => {
                let scope_id = self.scope_stack[pos];
                self.finish_overlay_scope(scope_id);
                self.scope_stack.truncate(pos);
                scope_id
            }
        }
    }

    pub fn define_variable(&mut self, var_name_id: NodeId, is_mutable: bool) {
        let var_name = if matches!(self.compiler.get_node(var_name_id), AstNode::RowReference) {
            b"it".as_slice()
        } else {
            self.compiler.get_span_contents(var_name_id)
        };
        let var_name = trim_var_name(var_name).to_vec();

        let current_scope_id = self
            .scope_stack
            .last()
            .expect("internal error: missing scope frame id");

        self.scope[current_scope_id.get()]
            .variables
            .insert(var_name, var_name_id);

        let var = Variable { is_mutable };
        self.variables.push(var);
        let var_id = VarId::new(self.variables.len() - 1);

        // let the definition of a variable also count as its use
        self.var_resolution.insert(var_name_id, var_id);
    }

    fn define_flag_variable(&mut self, name: NodeId) {
        self.define_variable(name, false);
        let original = trim_var_name(self.compiler.get_span_contents(name));
        if original.contains(&b'-') {
            let normalized = original
                .iter()
                .map(|&byte| if byte == b'-' { b'_' } else { byte })
                .collect();
            let frame = self.scope_stack.last().expect("parameter scope");
            self.scope[frame.get()].variables.remove(original);
            self.scope[frame.get()].variables.insert(normalized, name);
        }
    }

    pub fn define_type_decl(&mut self, type_name_id: NodeId, type_decl: TypeDecl) {
        let type_name = self.compiler.get_span_contents(type_name_id).to_vec();

        let current_scope_id = self
            .scope_stack
            .last()
            .expect("internal error: missing scope frame id");

        self.scope[current_scope_id.get()]
            .type_decls
            .insert(type_name, type_name_id);

        let name = self.compiler.get_span_contents(type_name_id);
        self.scope[current_scope_id.get()].hidden.types.remove(name);
        self.type_decls.push(type_decl);
        let type_id = TypeDeclId::new(self.type_decls.len() - 1);

        // let the definition of a type also count as its use
        self.type_resolution.insert(type_name_id, type_id);
    }

    pub fn define_custom_decl(
        &mut self,
        decl_name_id: NodeId,
        params: NodeId,
        type_params: Option<NodeId>,
        decl_node_id: NodeId,
    ) {
        // TODO: Deduplicate code with define_variable()
        let decl_name = self.compiler.get_span_contents(decl_name_id);
        let decl_name = trim_decl_name(decl_name).to_vec();
        let decl = Declaration::new_custom(
            String::from_utf8_lossy(&decl_name).to_string(),
            params,
            type_params,
            self,
        );

        let current_scope_id = self
            .scope_stack
            .last()
            .expect("internal error: missing scope frame id");

        self.scope[current_scope_id.get()]
            .decls
            .insert(decl_name, decl_name_id);

        self.decls.push(decl);
        self.decl_nodes.push(decl_node_id);

        let decl_id = DeclId::new(self.decls.len() - 1);
        // let the definition of a decl also count as its use
        self.decl_resolution.insert(decl_name_id, decl_id);
    }

    pub fn define_decl(&mut self, decl_name_id: NodeId, decl_node_id: NodeId) {
        // TODO: Deduplicate code with define_variable()
        let decl_name = self.compiler.get_span_contents(decl_name_id);
        let decl_name = trim_decl_name(decl_name).to_vec();
        let decl = Declaration::new(String::from_utf8_lossy(&decl_name).to_string());

        let current_scope_id = self
            .scope_stack
            .last()
            .expect("internal error: missing scope frame id");

        self.scope[current_scope_id.get()]
            .decls
            .insert(decl_name, decl_name_id);

        self.decls.push(decl);
        self.decl_nodes.push(decl_node_id);

        let decl_id = DeclId::new(self.decls.len() - 1);
        // let the definition of a decl also count as its use
        self.decl_resolution.insert(decl_name_id, decl_id);
    }

    pub fn find_variable(&self, var_name: &[u8]) -> Option<NodeId> {
        for scope_id in self.scope_stack.iter().rev() {
            if self.scope[scope_id.get()]
                .hidden
                .variables
                .contains(var_name)
            {
                return None;
            }
            if let Some(id) = self.scope[scope_id.get()].variables.get(var_name) {
                return Some(*id);
            }
        }

        None
    }

    fn record_source_directories(&mut self, node: NodeId) {
        if let Some(definition) = self.find_variable(b"NU_LIB_DIRS")
            && let Some(variable) = self.var_resolution.get(&definition)
            && let Some(value) = self.constants.get(variable)
        {
            self.source_directories.insert(node, value.clone());
        }
    }

    pub fn find_type(&self, type_name: &[u8]) -> Option<NodeId> {
        for scope_id in self.scope_stack.iter().rev() {
            if self.scope[scope_id.get()].hidden.types.contains(type_name) {
                return None;
            }
            if let Some(id) = self.scope[scope_id.get()].type_decls.get(type_name) {
                return Some(*id);
            }
        }

        None
    }

    pub fn find_decl(&self, var_name: &[u8]) -> Option<NodeId> {
        // TODO: Deduplicate code with find_variable()
        for (position, scope_id) in self.scope_stack.iter().enumerate().rev() {
            if self
                .file_module_boundaries
                .last()
                .is_some_and(|boundary| position < *boundary)
                && self.runtime_builtin(var_name).is_some()
            {
                return None;
            }
            if let Some(id) = self.scope[scope_id.get()].decls.get(var_name) {
                if !self.local_hidden(self.decl_resolution[id]) {
                    return Some(*id);
                }
            }
        }

        None
    }

    fn find_imported_command(&self, name: &[u8]) -> Option<BuiltinId> {
        for (position, scope) in self.scope_stack.iter().enumerate().rev() {
            if self
                .file_module_boundaries
                .last()
                .is_some_and(|boundary| position < *boundary)
                && self.runtime_builtin(name).is_some()
            {
                return None;
            }
            let frame = &self.scope[scope.get()];
            if let Some(id) = frame.runtime_commands.get(name) {
                if !self
                    .compiler
                    .runtime_commands
                    .get(id)
                    .is_some_and(|id| self.runtime_hidden(*id))
                {
                    return Some(*id);
                }
            }
            if frame
                .decls
                .get(name)
                .is_some_and(|node| !self.local_hidden(self.decl_resolution[node]))
            {
                return None;
            }
        }
        None
    }

    fn activate_local_command(&mut self, name: NodeId) {
        let name = trim_decl_name(self.compiler.get_span_contents(name));
        if let Some(scope) = self.scope_stack.last() {
            self.scope[scope.get()].runtime_commands.remove(name);
            self.scope[scope.get()].hidden.commands.remove(name);
        }
    }
}

/// Command names are the longest matching prefix of consecutive local Name
/// nodes. Completion shares the resolver's head ordering, including multiword
/// names, without running strict argument validation on unfinished input.
pub(crate) fn command_head_candidates(
    compiler: &Compiler,
    parts: &[NodeId],
) -> Vec<(usize, String)> {
    let length = parts
        .iter()
        .take_while(|&&node| matches!(compiler.get_node(node), AstNode::Name))
        .count();
    (1..=length)
        .rev()
        .map(|length| {
            (
                length,
                parts[..length]
                    .iter()
                    .map(|&node| compiler.node_as_str(node))
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        })
        .collect()
}

fn trim_var_name(name: &[u8]) -> &[u8] {
    if name.starts_with(b"$") && name.len() > 1 {
        &name[1..]
    } else {
        name
    }
}
fn trim_decl_name(name: &[u8]) -> &[u8] {
    if (name.starts_with(b"'") && name.ends_with(b"'"))
        || (name.starts_with(b"\"") && name.ends_with(b"\""))
        || (name.starts_with(b"`") && name.ends_with(b"`"))
    {
        &name[1..name.len() - 1]
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compiler::Compiler,
        lexer::lex,
        parser::Parser,
        protocol::{Command, Signature},
        typechecker::Type,
    };
    use nu_protocol::{
        PipelineData, ShellError,
        engine::{Call, EngineState, Stack},
    };

    #[derive(Clone)]
    struct ResolverTestCommand;

    impl Command for ResolverTestCommand {
        fn name(&self) -> &str {
            "resolver-test"
        }

        fn signature(&self) -> Signature {
            Signature::new(self.name())
                .required("required", Type::Any, "")
                .optional("optional", Type::Any, "")
                .rest("rest", Type::Any, "")
                .named("value", Type::Any, "", Some('v'))
                .switch("switch", "", Some('s'))
                .required_named("needed", Type::Any, "", Some('n'))
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            unreachable!("resolver tests never run commands")
        }
    }

    fn resolve_test_call(source: &[u8]) -> (Compiler, NodeId) {
        let mut compiler = Compiler::new();
        compiler.add_file("resolver-test.nu", source);
        let (tokens, lex_error) = lex(source, 0);
        assert!(lex_error.is_ok());
        compiler = Parser::new(compiler, tokens).parse();
        assert!(compiler.errors.is_empty());

        let root = NodeId::new(compiler.ast_nodes.len() - 1);
        let call = compiler.get_block(root).nodes[0];
        let builtin_id = BuiltinId::new(compiler.builtins.len());
        compiler.builtins.push(Box::new(ResolverTestCommand));
        compiler
            .builtins_map
            .insert(b"resolver-test".to_vec(), builtin_id);

        (compiler, call)
    }

    #[test]
    fn resolves_builtin_signature_fields() {
        let (compiler, call) = resolve_test_call(
            b"resolver-test --value named -s --needed required first second third fourth",
        );
        let mut resolver = Resolver::new(&compiler);
        resolver.resolve();

        assert!(resolver.errors.is_empty());
        let resolution = &resolver.call_resolution[&call];
        assert!(matches!(resolution.decl_id, Decl::Builtin(_)));
        assert_eq!(resolution.resolved.len(), 6);
        assert!(matches!(
            resolution.resolved[0],
            ResolvedArg::FlagParam {
                param: ResolvedParam::Builtin(0),
                value: Some(_),
            }
        ));
        assert!(matches!(
            resolution.resolved[1],
            ResolvedArg::SwitchFlagParam {
                param: ResolvedParam::Builtin(1),
                is_on: true,
            }
        ));
        assert!(matches!(
            resolution.resolved[2],
            ResolvedArg::FlagParam {
                param: ResolvedParam::Builtin(2),
                value: Some(_),
            }
        ));
        assert!(matches!(
            resolution.resolved[3],
            ResolvedArg::RequiedPosParam {
                param: ResolvedParam::Builtin(0),
                ..
            }
        ));
        assert!(matches!(
            resolution.resolved[4],
            ResolvedArg::OptionalPosParam {
                param: ResolvedParam::Builtin(0),
                value: Some(_),
            }
        ));
        assert!(matches!(
            &resolution.resolved[5],
            ResolvedArg::RestParam {
                param: ResolvedParam::Builtin(0),
                values,
            } if values.len() == 2
        ));
    }

    #[test]
    fn reports_missing_builtin_requirements() {
        let (compiler, call) = resolve_test_call(b"resolver-test");
        let mut resolver = Resolver::new(&compiler);
        resolver.resolve();

        assert_eq!(resolver.errors.len(), 2);
        assert_eq!(resolver.errors[0].message, "too less arguments provided");
        assert_eq!(
            resolver.errors[1].message,
            "required flag `needed` was not provided"
        );
        assert!(resolver.errors.iter().all(|error| error.node_id == call));
    }
}
