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
    pub modules: HashMap<Vec<u8>, NodeId>,
    /// Runtime commands imported inside this lexical scope.
    pub runtime_commands: HashMap<Vec<u8>, BuiltinId>,
    /// Names hidden from this scope and all outer scopes for later lookups.
    pub hidden_names: std::collections::HashSet<Vec<u8>>,
    /// Node that defined the scope frame (e.g., a block or overlay)
    pub node_id: NodeId,
}

impl Frame {
    pub fn new(scope_type: FrameType, node_id: NodeId) -> Self {
        Frame {
            frame_type: scope_type,
            variables: HashMap::new(),
            type_decls: HashMap::new(),
            decls: HashMap::new(),
            modules: HashMap::new(),
            runtime_commands: HashMap::new(),
            hidden_names: std::collections::HashSet::new(),
            node_id,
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
    /// A type alias. Holds the aliased type node.
    Alias(NodeId),
    // In the future, we may have type aliases, user-defined classes, etc.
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
    pub attribute_names: HashMap<NodeId, String>,
    pub(crate) row_conditions: HashMap<NodeId, crate::row_conditions::RowPlan>,
    pub shaped_cell_paths: std::collections::HashSet<NodeId>,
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
    pub modules: HashMap<NodeId, crate::modules::Exports>,
    pub imports: HashMap<NodeId, crate::modules::Import>,
    pub constant_initializers: HashMap<VarId, NodeId>,
    pub namespace_constants: crate::modules::NamespaceConstants,
    pub errors: Vec<SourceError>,
}

impl NameBindings {
    pub fn new() -> Self {
        Self {
            attribute_names: HashMap::new(),
            row_conditions: HashMap::new(),
            shaped_cell_paths: Default::default(),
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
            modules: HashMap::new(),
            imports: HashMap::new(),
            constant_initializers: HashMap::new(),
            namespace_constants: HashMap::new(),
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
    attribute_names: HashMap<NodeId, String>,
    row_conditions: HashMap<NodeId, crate::row_conditions::RowPlan>,
    resolved_closures: std::collections::HashSet<NodeId>,
    shaped_cell_paths: std::collections::HashSet<NodeId>,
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
    pub modules: HashMap<NodeId, crate::modules::Exports>,
    pub imports: HashMap<NodeId, crate::modules::Import>,
    pub constant_initializers: HashMap<VarId, NodeId>,
    pub namespace_constants: crate::modules::NamespaceConstants,
    resolving_modules: std::collections::HashSet<NodeId>,
    alias_scopes: HashMap<DeclId, Vec<ScopeId>>,
    alias_builtin_targets: HashMap<DeclId, (BuiltinId, usize)>,
    /// Errors encountered during name binding
    pub errors: Vec<SourceError>,
}

impl<'a> Resolver<'a> {
    pub fn new(compiler: &'a Compiler) -> Self {
        let mut resolver = Self {
            attribute_names: HashMap::new(),
            row_conditions: HashMap::new(),
            resolved_closures: Default::default(),
            shaped_cell_paths: Default::default(),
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
            modules: compiler.sources.native_exports.clone(),
            imports: HashMap::new(),
            constant_initializers: HashMap::new(),
            namespace_constants: HashMap::new(),
            resolving_modules: std::collections::HashSet::new(),
            errors: vec![],
            alias_scopes: HashMap::new(),
            alias_builtin_targets: HashMap::new(),
        };
        resolver.seed_native_constants();
        resolver
    }

    /// Create a resolver carrying a host-provided visible scope. This is used
    /// for fresh REPL submissions: imported variables retain their local IDs
    /// and resolve through the synthetic seed frame, while the submitted root
    /// receives a new child frame.
    pub fn with_seeded_bindings(compiler: &'a Compiler) -> Self {
        let mut resolver = Self::new(compiler);
        resolver.scope = compiler.scope.clone();
        resolver.variables = compiler.variables.clone();
        resolver.var_resolution = compiler.var_resolution.clone();
        resolver.type_decls = compiler.type_decls.clone();
        resolver.type_resolution = compiler.type_resolution.clone();
        resolver.decls = compiler.decls.clone();
        resolver.decl_nodes = compiler.decl_nodes.clone();
        resolver.decl_resolution = compiler.decl_resolution.clone();
        resolver.call_resolution = compiler.call_resolution.clone();
        resolver.modules = compiler.modules.clone();
        resolver
            .modules
            .extend(compiler.sources.native_exports.clone());
        resolver.imports = compiler.imports.clone();
        resolver.constant_initializers = compiler.constant_initializers.clone();
        resolver.namespace_constants = compiler.namespace_constants.clone();
        if !resolver.scope.is_empty() {
            resolver.scope_stack.push(ScopeId::ZERO);
        }
        resolver.seed_native_constants();
        resolver
    }

    fn seed_native_constants(&mut self) {
        let mut nodes: Vec<_> = self
            .compiler
            .sources
            .native_constants
            .keys()
            .copied()
            .collect();
        nodes.sort();
        for node in nodes {
            if !self.var_resolution.contains_key(&node) {
                let var = VarId::new(self.variables.len());
                self.variables.push(Variable { is_mutable: false });
                self.var_resolution.insert(node, var);
            }
        }
    }

    pub fn to_name_bindings(self) -> NameBindings {
        NameBindings {
            row_conditions: self.row_conditions,
            shaped_cell_paths: self.shaped_cell_paths,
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
            attribute_names: self.attribute_names,
            modules: self.modules,
            imports: self.imports,
            constant_initializers: self.constant_initializers,
            namespace_constants: self.namespace_constants,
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

    pub fn resolve(&mut self) {
        if let Some(root) = self.compiler.root {
            self.resolve_node(root)
        }
    }

    /// Resolve one preparation-time expression using constants visible at its
    /// source position. This does not resolve the unprepared import graph or
    /// publish any IDs into the compiler's final arenas.
    pub(crate) fn prepare_expression(
        mut self,
        node: NodeId,
        frames: &[Vec<NodeId>],
        prepared: Option<NameBindings>,
        path_stack: Vec<ScopeId>,
        positions: &[usize],
    ) -> (NameBindings, Vec<ScopeId>) {
        if let Some(prepared) = prepared {
            self.scope = prepared.scope;
            self.scope_stack = path_stack;
            self.variables = prepared.variables;
            self.var_resolution = prepared.var_resolution;
            self.call_resolution = prepared.call_resolution;
            self.constant_initializers = prepared.constant_initializers;
            self.namespace_constants = prepared.namespace_constants;
            self.seed_native_constants();
        }
        let existing = self.scope_stack.clone();
        for (index, frame) in frames.iter().enumerate() {
            if let Some(&scope) = existing.get(index) {
                if self.scope_stack.len() <= index {
                    self.scope_stack.push(scope);
                }
            } else {
                self.enter_scope(node);
            }
            self.scope_stack.truncate(index + 1);
            for &declaration in frame
                .iter()
                .skip(positions.get(index).copied().unwrap_or_default())
            {
                if let AstNode::Const {
                    variable_name,
                    initializer,
                    ..
                } = *self.compiler.get_node(declaration)
                {
                    self.resolve_node(initializer);
                    self.define_variable(variable_name, false);
                    self.constant_initializers
                        .insert(self.var_resolution[&variable_name], initializer);
                }
            }
        }
        self.resolve_node(node);
        let stack = self.scope_stack.clone();
        (self.to_name_bindings(), stack)
    }

    pub fn resolve_node(&mut self, node_id: NodeId) {
        if self.compiler.sources.noops.contains(&node_id) {
            if let Some((expression, _)) = self.compiler.sources.paths.get(&node_id) {
                self.resolve_node(*expression);
            }
            return;
        }
        // TODO: Move node_id param to the end, same as in typechecker
        match self.compiler.ast_nodes[node_id.get()] {
            AstNode::Variable => self.resolve_variable(node_id),
            AstNode::StringInterp(string_interp_id) => {
                let string_interp = &self.compiler.string_interps[string_interp_id.get()];
                for part in &string_interp.parts {
                    self.resolve_node(*part);
                }
            }
            AstNode::Call(_) => {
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
                self.resolve_call(node_id, &parts)
            }
            AstNode::Where { call } => self.resolve_node(call),
            AstNode::Run { call } => self.resolve_node(call),
            AstNode::Source { .. } => {
                if let Some((expression, _)) = self.compiler.sources.paths.get(&node_id) {
                    self.resolve_node(*expression);
                }
                if let Some(&root) = self.compiler.sources.sourced.get(&node_id) {
                    // `source` extends the caller's lexical scope. It is not an
                    // executable closure and must not add a new scope frame.
                    self.resolve_statements(root);
                } else {
                    self.error(
                        "Source file was not prepared by the local frontend",
                        node_id,
                    );
                }
            }
            AstNode::SourceEnv { .. } => {
                if let Some((expression, _)) = self.compiler.sources.paths.get(&node_id) {
                    self.resolve_node(*expression);
                }
                if let Some(&root) = self.compiler.sources.sourced.get(&node_id) {
                    self.resolve_block(root, None);
                } else {
                    self.error(
                        "Source file was not prepared by the local frontend",
                        node_id,
                    );
                }
            }
            AstNode::ExportEnv { block } => self.resolve_node(block),
            AstNode::OverlayNew { .. } => {}
            AstNode::OverlayUse { module, members } => {
                self.resolve_node(module);
                if let Some(members) = members {
                    self.resolve_node(members);
                }
            }
            AstNode::OverlayHide { name } => self.hide_name(name),
            AstNode::Block(_) => self.resolve_block(node_id, None),
            AstNode::Closure { params, block } => {
                if !self.resolved_closures.insert(node_id) {
                    return;
                }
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
                attributes,
                name,
                type_params,
                params,
                in_out_types,
                block,
                env: _,
                wrapped: _,
            } => {
                if let Some(attributes) = attributes {
                    for &attribute in &self.compiler.attributes[attributes.get()].nodes {
                        self.resolve_attribute(attribute);
                    }
                }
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
            AstNode::TypeAlias { name, ty } => {
                if !self.type_resolution.contains_key(&name) {
                    self.define_type_decl(name, TypeDecl::Alias(ty));
                }
                self.resolve_node(ty);
            }
            AstNode::Module { name, block } => {
                let name = trim_decl_name(self.compiler.get_span_contents(name)).to_vec();
                self.resolve_module(block, name.clone());
                if let Some(scope) = self.scope_stack.last() {
                    self.scope[scope.get()].modules.insert(name, block);
                }
            }
            AstNode::Use { module, members } => {
                self.resolve_import(node_id, module, members);
            }
            AstNode::Export { inner } => self.resolve_node(inner),
            AstNode::Hide { names } => {
                self.resolve_node(names);
                if let AstNode::List(id) = self.compiler.get_node(names) {
                    for name in &self.compiler.lists[id.get()].items {
                        self.hide_name(*name);
                    }
                }
            }
            AstNode::Alias { new_name, old_name } => {
                if !self.decl_resolution.contains_key(&new_name) {
                    self.define_decl(new_name, node_id);
                }
                self.activate_local_command(new_name);
                self.validate_alias_cycle(self.decl_resolution[&new_name], node_id);
                for (head, name) in
                    command_head_candidates(self.compiler, &self.compiler.get_call(old_name).parts)
                {
                    let builtin = self.find_imported_command(name.as_bytes()).or_else(|| {
                        let future_or_absent = self.find_decl(name.as_bytes()).is_none_or(|decl| {
                            let declaration = self.decl_nodes[self.decl_resolution[&decl].get()];
                            self.compiler.get_span(declaration).start
                                > self.compiler.get_span(node_id).start
                        });
                        future_or_absent
                            .then(|| self.compiler.find_builtin(name.as_bytes()))
                            .flatten()
                    });
                    if let Some(builtin) = builtin {
                        self.alias_builtin_targets
                            .insert(self.decl_resolution[&new_name], (builtin, head));
                        break;
                    }
                    if self.find_decl(name.as_bytes()).is_some() {
                        break;
                    }
                }
                let errors = self.errors.len();
                let parts = self.compiler.get_call(old_name).parts.clone();
                self.resolve_call(old_name, &parts);
                if !self.row_conditions.contains_key(&old_name)
                    && !self.compiler.row_targets.contains_key(&old_name)
                {
                    self.errors.truncate(errors);
                    self.call_resolution.remove(&old_name);
                }
                for &part in self.compiler.get_call(old_name).parts.iter().skip(1) {
                    self.resolve_node(part);
                }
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
                                if self.annotation_is_cell_path(ty)
                                    && let Some(default) = default
                                {
                                    self.shape_cell_path_literal(default);
                                }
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
                                if ty.is_some_and(|ty| self.annotation_is_cell_path(ty)) {
                                    self.shape_cell_path_literal(default);
                                }
                            }
                            let AstNode::FlagLong(name) = self.compiler.ast_nodes[long.get()]
                            else {
                                unreachable!()
                            };
                            self.define_variable(name, false);
                        }
                        AstNode::SwitchFlagParam { long, .. } => {
                            let AstNode::FlagLong(long) = self.compiler.ast_nodes[long.get()]
                            else {
                                panic!(
                                    "internal error: switch flag's long name is not a long flag"
                                );
                            };
                            self.define_variable(long, false);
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
                if let Some(ty) = ty {
                    self.resolve_node(ty);
                }
                self.resolve_node(initializer);
                self.define_variable(variable_name, false);
                self.constant_initializers
                    .insert(self.var_resolution[&variable_name], initializer);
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
            AstNode::Not(operand) => self.resolve_node(operand),
            AstNode::RangeBounds {
                start, next, end, ..
            } => {
                for bound in [start, next, end].into_iter().flatten() {
                    self.resolve_node(bound);
                }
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
                for (index, &(pattern, body)) in matched.match_arms.iter().enumerate() {
                    self.enter_scope(pattern);
                    self.resolve_pattern(pattern);
                    if let Some(guard) = matched.guards[index] {
                        self.resolve_node(guard);
                    }
                    self.resolve_node(body);
                    self.exit_scope();
                }
            }
            AstNode::Statement(node) | AstNode::Spread(node) | AstNode::Return(Some(node)) => {
                self.resolve_node(node)
            }
            AstNode::Type { name, args, .. } => {
                self.resolve_type(name);
                if let Some(args) = args {
                    self.resolve_node(args);
                }
            }
            AstNode::RecordType { fields, .. } => {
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
            AstNode::RestPattern(variable) => {
                if let Some(variable) = variable {
                    self.resolve_pattern(*variable);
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
            AstNode::Range { .. } | AstNode::RangeBounds { .. } => self.resolve_node(node),
            AstNode::Int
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
        let var_name = self
            .compiler
            .synthetic_variable_names
            .get(&unbound_node_id)
            .map(Vec::as_slice)
            .unwrap_or_else(|| trim_var_name(self.compiler.get_span_contents(unbound_node_id)));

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
            | b"number" | b"string" | b"oneof" | b"range" | b"binary" | b"duration"
            | b"filesize" | b"datetime" | b"glob" | b"path" | b"directory" | b"cell-path" => return,
            _ => {}
        }

        if let Some(node_id) = self.find_type(type_name) {
            let type_id = self
                .type_resolution
                .get(&node_id)
                .expect("internal error: missing resolved type");

            self.type_resolution.insert(unbound_node_id, *type_id);
        } else {
            self.error(
                &format!("type `{}` not found", String::from_utf8_lossy(type_name)),
                unbound_node_id,
            );
        }
    }

    pub fn resolve_call(&mut self, node: NodeId, parts: &[NodeId]) {
        if let Some(&(builtin, head_parts)) = self.compiler.row_targets.get(&node) {
            let mut resolution = self.resolve_builtin_call(builtin, node, &parts[head_parts..]);
            resolution.head_parts = head_parts;
            resolution.ordered = self.ordered_arguments(&resolution, &parts[head_parts..]);
            resolution.expanded_parts = Some(parts.to_vec());
            self.call_resolution.insert(node, resolution);
            for &part in &parts[head_parts..] {
                self.resolve_node(part);
            }
            return;
        }
        self.resolve_call_parts(
            node,
            parts,
            self.compiler.get_call(node).has_caret,
            self.compiler.get_call(node).force_builtin,
            &mut vec![],
        );
    }

    fn resolve_attribute(&mut self, node: NodeId) {
        let parts = &self.compiler.get_call(node).parts;
        for (head, name) in command_head_candidates(self.compiler, parts) {
            let full = format!("attr {name}");
            let imported = self.find_imported_command(full.as_bytes());
            let local = self
                .find_decl(full.as_bytes())
                .map(|node| self.decl_resolution[&node]);
            let builtin = imported.or_else(|| {
                local
                    .is_none()
                    .then(|| self.compiler.find_builtin(full.as_bytes()))
                    .flatten()
            });
            let args = &parts[head..];
            if let Some(builtin) = builtin {
                let mut resolution = self.resolve_builtin_call(builtin, node, args);
                resolution.head_parts = head;
                resolution.ordered = self.ordered_arguments(&resolution, args);
                resolution.expanded_parts = Some(parts.to_vec());
                self.call_resolution.insert(node, resolution);
            } else if let Some(local) = local {
                match *self.compiler.get_node(self.decl_nodes[local.get()]) {
                    AstNode::Alias { old_name, .. } => {
                        let template = self.compiler.get_call(old_name);
                        let mut expanded = template.parts.clone();
                        expanded.extend_from_slice(args);
                        let caller = self.scope_stack.clone();
                        if let Some(scope) = self.alias_scopes.get(&local) {
                            self.scope_stack = scope.clone();
                        }
                        if let Some(&(builtin, head)) = self.alias_builtin_targets.get(&local) {
                            let mut resolution =
                                self.resolve_builtin_call(builtin, node, &expanded[head..]);
                            resolution.head_parts = head;
                            resolution.ordered =
                                self.ordered_arguments(&resolution, &expanded[head..]);
                            resolution.expanded_parts = Some(expanded.clone());
                            self.call_resolution.insert(node, resolution);
                        } else {
                            self.resolve_call_parts(
                                node,
                                &expanded,
                                template.has_caret,
                                template.force_builtin,
                                &mut vec![local],
                            );
                        }
                        self.scope_stack = caller;
                    }
                    _ => {
                        self.error(
                            "Command attributes must resolve to const-capable commands",
                            node,
                        );
                        return;
                    }
                }
            } else {
                continue;
            }
            self.attribute_names.insert(node, name);
            if let Some(resolution) = self.call_resolution.get(&node).cloned() {
                for arg in &resolution.ordered {
                    let value = match arg {
                        OrderedArg::Positional { value, .. } | OrderedArg::Spread { value, .. } => {
                            Some(*value)
                        }
                        OrderedArg::Named { value, .. } => *value,
                    };
                    if let Some(value) = value {
                        if !matches!(self.compiler.get_node(value), AstNode::Closure { .. }) {
                            self.resolve_node(value);
                        }
                    }
                }
            }
            return;
        }
        self.error("Unknown command attribute", node);
    }

    fn resolve_call_parts(
        &mut self,
        node: NodeId,
        parts: &[NodeId],
        caret: bool,
        force_builtin: bool,
        aliases: &mut Vec<DeclId>,
    ) {
        let mut head_parts = 1;
        if !caret {
            for (length, name) in command_head_candidates(self.compiler, parts) {
                let n = length - 1;
                let resolution = if force_builtin {
                    self.compiler
                        .forced_builtins_map
                        .get(name.as_bytes())
                        .copied()
                        .or_else(|| {
                            self.compiler
                                .forced_builtins_map
                                .is_empty()
                                .then(|| self.compiler.find_builtin(name.as_bytes()))
                                .flatten()
                        })
                        .map(|id| self.resolve_builtin_call(id, node, &parts[n + 1..]))
                } else if let Some(id) = self.find_imported_command(name.as_bytes()) {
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
                        if let Some(&(builtin, head)) = self.alias_builtin_targets.get(&id) {
                            let mut resolution =
                                self.resolve_builtin_call(builtin, node, &expanded[head..]);
                            resolution.head_parts = head;
                            resolution.ordered =
                                self.ordered_arguments(&resolution, &expanded[head..]);
                            self.shape_cell_path_arguments(&resolution);
                            resolution.expanded_parts = Some(expanded.clone());
                            if !self.row_conditions.contains_key(old_name)
                                && let Some(plan) =
                                    crate::row_conditions::plan(self.compiler, node, &resolution)
                            {
                                self.row_conditions.insert(node, plan);
                            }
                            self.call_resolution.insert(node, resolution);
                            for &arg in &expanded[head..] {
                                self.resolve_node(arg);
                            }
                        } else {
                            self.resolve_call_parts(
                                node,
                                &expanded,
                                template.has_caret,
                                template.force_builtin,
                                aliases,
                            );
                        }
                        aliases.pop();
                        self.scope_stack = caller_scope;
                        return;
                    }
                    let mut resolution = self.resolve_custom_call(id, declaration, &parts[n + 1..]);
                    resolution.external =
                        matches!(self.compiler.get_node(declaration), AstNode::Extern { .. });
                    Some(resolution)
                } else {
                    self.compiler
                        .find_builtin(name.as_bytes())
                        .map(|id| self.resolve_builtin_call(id, node, &parts[n + 1..]))
                };
                if let Some(mut resolution) = resolution {
                    head_parts = n + 1;
                    resolution.head_parts = head_parts;
                    resolution.ordered = self.ordered_arguments(&resolution, &parts[head_parts..]);
                    self.shape_cell_path_arguments(&resolution);
                    resolution.expanded_parts = Some(parts.to_vec());
                    if !aliases.iter().any(|id|matches!(self.compiler.get_node(self.decl_nodes[id.get()]),AstNode::Alias{old_name,..} if self.row_conditions.contains_key(old_name))) {
                        if let Some(plan)=crate::row_conditions::plan(self.compiler,node,&resolution) {
                            self.row_conditions.insert(node,plan);
                        }
                    }
                    self.call_resolution.insert(node, resolution);
                    break;
                }
            }
        }
        if force_builtin && !self.call_resolution.contains_key(&node) {
            self.error("Forced builtin command was not found", node);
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

    /// Preserve a literal's signature-selected value kind. Variable arguments
    /// remain values: a string variable denotes one column, not a dotted path.
    fn shape_cell_path_arguments(&mut self, resolution: &CallResolution) {
        use nu_protocol::SyntaxShape;
        fn cell_path_shape(shape: &SyntaxShape) -> bool {
            matches!(shape, SyntaxShape::CellPath)
        }
        for arg in &resolution.resolved {
            let (param, values, kind): (&ResolvedParam, Vec<NodeId>, u8) = match arg {
                ResolvedArg::RequiedPosParam { param, value } => (param, vec![*value], 0),
                ResolvedArg::OptionalPosParam { param, value } => {
                    (param, value.iter().copied().collect(), 1)
                }
                ResolvedArg::RestParam { param, values } => (param, values.clone(), 2),
                ResolvedArg::FlagParam { param, value } => {
                    (param, value.iter().copied().collect(), 3)
                }
                _ => continue,
            };
            let shaped = match (resolution.decl_id, param) {
                (Decl::Builtin(builtin), ResolvedParam::Builtin(index)) => self
                    .compiler
                    .builtin_signatures
                    .get(&builtin)
                    .and_then(|signature| match kind {
                        0 => signature.required_positional.get(*index).map(|p| &p.shape),
                        1 => signature.optional_positional.get(*index).map(|p| &p.shape),
                        2 => signature.rest_positional.as_ref().map(|p| &p.shape),
                        _ => signature.named.get(*index).and_then(|p| p.arg.as_ref()),
                    })
                    .is_some_and(cell_path_shape),
                (_, ResolvedParam::Custom(param)) => {
                    let ty = match *self.compiler.get_node(*param) {
                        AstNode::PosParam { ty, .. }
                        | AstNode::RestParam { ty, .. }
                        | AstNode::FlagParam { ty, .. } => ty,
                        _ => None,
                    };
                    ty.is_some_and(|ty| self.annotation_is_cell_path(ty))
                }
                _ => false,
            };
            if shaped {
                for node in values {
                    self.shape_cell_path_literal(node);
                }
            }
        }
    }

    fn annotation_is_cell_path(&self, mut node: NodeId) -> bool {
        for _ in 0..=self.type_decls.len() {
            let AstNode::Type { name, .. } = *self.compiler.get_node(node) else {
                return false;
            };
            if self.compiler.get_span_contents(name) == b"cell-path" {
                return true;
            }
            let Some(id) = self.type_resolution.get(&name).or_else(|| {
                self.find_type(self.compiler.get_span_contents(name))
                    .and_then(|name| self.type_resolution.get(&name))
            }) else {
                return false;
            };
            let TypeDecl::Alias(ty) = self.type_decls[id.get()] else {
                return false;
            };
            node = ty;
        }
        false
    }

    fn shape_cell_path_literal(&mut self, node: NodeId) {
        let mut head = node;
        while let AstNode::MemberAccess { target, .. } = *self.compiler.get_node(head) {
            head = target;
        }
        if matches!(
            self.compiler.get_node(head),
            AstNode::Name
                | AstNode::String
                | AstNode::RawString
                | AstNode::Int
                | AstNode::Float
                | AstNode::True
                | AstNode::False
        ) && !self.compiler.get_span_contents(node).starts_with(b"(")
        {
            self.shaped_cell_paths.insert(node);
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
                    let next = args.get(i + 1).copied();
                    let switch_value =
                        !flag.2 && next.is_some_and(|value| self.attached_flag_value(arg, value));
                    let value = if flag.2 || switch_value {
                        i += 1;
                        args.get(i).copied()
                    } else {
                        None
                    };
                    let attached = value.is_some_and(|value| self.attached_flag_value(arg, value));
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

    fn attached_flag_value(&self, flag: NodeId, value: NodeId) -> bool {
        let end = self.compiler.get_span(flag).end;
        let start = self.compiler.get_span(value).start;
        self.compiler.source.get(end..start).is_some_and(|gap| {
            gap.starts_with(b"=")
                && gap[1..]
                    .iter()
                    .all(|byte| byte.is_ascii_whitespace() || *byte == b'(')
        })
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
            if matches!(arg, AstNode::FlagShort(_) | AstNode::FlagShortGroup(_))
                && args
                    .get(args_index + 1)
                    .is_some_and(|&value| self.attached_flag_value(arg_node_id, value))
            {
                self.error(
                    "Short flags cannot use an attached equals value",
                    arg_node_id,
                );
            }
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
                            if let Some(&value) = args
                                .get(args_index + 1)
                                .filter(|&&value| self.attached_flag_value(arg_node_id, value))
                            {
                                args_index += 1;
                                resolved_args.push(ResolvedArg::FlagParam {
                                    param: ResolvedParam::Custom(flag.param),
                                    value: Some(value),
                                });
                            } else {
                                resolved_args.push(ResolvedArg::SwitchFlagParam {
                                    param: ResolvedParam::Custom(flag.param),
                                    is_on: true,
                                });
                            }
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
                            if let Some(&value) = args
                                .get(args_index + 1)
                                .filter(|&&value| self.attached_flag_value(arg_node_id, value))
                            {
                                args_index += 1;
                                resolved_args.push(ResolvedArg::FlagParam {
                                    param: ResolvedParam::Custom(flag.param),
                                    value: Some(value),
                                });
                            } else {
                                resolved_args.push(ResolvedArg::SwitchFlagParam {
                                    param: ResolvedParam::Custom(flag.param),
                                    is_on: true,
                                });
                            }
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
            if matches!(
                self.compiler.get_node(arg_node_id),
                AstNode::FlagShort(_) | AstNode::FlagShortGroup(_)
            ) && args
                .get(args_index + 1)
                .is_some_and(|&value| self.attached_flag_value(arg_node_id, value))
            {
                self.error(
                    "Short flags cannot use an attached equals value",
                    arg_node_id,
                );
            }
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
                        if flag.arg.is_some()
                            || args
                                .get(args_index + 1)
                                .is_some_and(|&value| self.attached_flag_value(arg_node_id, value))
                        {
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
                        if flag.arg.is_some()
                            || args
                                .get(args_index + 1)
                                .is_some_and(|&value| self.attached_flag_value(arg_node_id, value))
                        {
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
        let block = self.compiler.get_block(node_id);

        let mut names = std::collections::HashSet::new();
        for &statement in &block.nodes {
            let inner = crate::modules::unwrap_export(self.compiler, statement);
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
                AstNode::TypeAlias { name, ty } => {
                    if !self.type_resolution.contains_key(name) {
                        self.define_type_decl(*name, TypeDecl::Alias(*ty));
                    }
                }
                _ => (),
            }
        }
        for inner_node_id in &block.nodes {
            self.resolve_node(*inner_node_id);
        }
    }

    fn resolve_module(&mut self, block: NodeId, name: Vec<u8>) {
        if self.modules.contains_key(&block) {
            return;
        }
        if !self.resolving_modules.insert(block) {
            self.error("Cyclic module dependency", block);
            return;
        }
        let scope = ScopeId::new(self.scope.len());
        self.resolve_block(block, None);
        let mut exports = crate::modules::Exports {
            name,
            scope: Some(scope),
            ..Default::default()
        };
        for &statement in &self.compiler.get_block(block).nodes {
            match *self.compiler.get_node(statement) {
                AstNode::Export { inner } => match *self.compiler.get_node(inner) {
                    AstNode::Def { name, .. }
                    | AstNode::Extern { name, .. }
                    | AstNode::Alias { new_name: name, .. } => {
                        exports.declarations.insert(
                            trim_decl_name(self.compiler.get_span_contents(name)).to_vec(),
                            name,
                        );
                    }
                    AstNode::Const { variable_name, .. } => {
                        exports.constants.insert(
                            trim_var_name(self.compiler.get_span_contents(variable_name)).to_vec(),
                            variable_name,
                        );
                    }
                    AstNode::TypeAlias { name, .. } => {
                        exports.types.insert(
                            trim_decl_name(self.compiler.get_span_contents(name)).to_vec(),
                            name,
                        );
                    }
                    AstNode::Module { name, block } => {
                        exports.modules.insert(
                            trim_decl_name(self.compiler.get_span_contents(name)).to_vec(),
                            block,
                        );
                    }
                    AstNode::Use { .. } => {
                        if let Some(import) = self.imports.get(&inner) {
                            exports.declarations.extend(import.declarations.clone());
                            exports
                                .runtime_commands
                                .extend(import.runtime_commands.clone());
                            exports.constants.extend(import.constants.clone());
                            exports.modules.extend(import.modules.clone());
                            exports.types.extend(import.types.clone());
                        }
                    }
                    _ => self.error("Unsupported module export", inner),
                },
                AstNode::ExportEnv { block } => exports.env_blocks.push(block),
                AstNode::Comment
                | AstNode::Def { .. }
                | AstNode::Extern { .. }
                | AstNode::Alias { .. }
                | AstNode::Const { .. }
                | AstNode::Module { .. }
                | AstNode::Use { .. }
                | AstNode::TypeAlias { .. } => {}
                _ => self.error(
                    "Executable statements are not allowed at module scope",
                    statement,
                ),
            }
        }
        self.modules.insert(block, exports);
        self.resolving_modules.remove(&block);
    }

    fn resolve_import(&mut self, node: NodeId, module: NodeId, members: Option<NodeId>) {
        if self.compiler.sources.paths.contains_key(&node) {
            self.resolve_node(module);
        }
        let name = self
            .compiler
            .sources
            .paths
            .get(&node)
            .and_then(|(_, value)| value.as_str().ok())
            .map(str::to_owned)
            .or_else(|| crate::modules::text(self.compiler, module).ok());
        let Some(name) = name else {
            self.error("Import module names must be compile-time strings", module);
            return;
        };
        let mut body = self
            .scope_stack
            .iter()
            .rev()
            .find_map(|id| self.scope[id.get()].modules.get(name.as_bytes()).copied());
        if body.is_none() {
            body = self.compiler.sources.imports.get(&node).copied();
        }
        let Some(mut body) = body else {
            self.error(&format!("Module not found: {name}"), module);
            return;
        };
        if !self.modules.contains_key(&body) {
            let name = self
                .compiler
                .sources
                .files
                .get(&body)
                .map_or_else(|| name.as_bytes().to_vec(), |file| file.name.clone());
            self.resolve_module(body, name);
        }
        let Some(mut exports) = self.modules.get(&body).cloned() else {
            return;
        };
        if self.compiler.sources.imports.contains_key(&node) {
            if let Some(stem) = std::path::Path::new(&name).file_stem() {
                exports.name = stem.to_string_lossy().as_bytes().to_vec();
            }
        }
        let head_body = body;
        let head_name = exports.name.clone();
        let env_blocks = exports.env_blocks.clone();
        let mut items = Vec::new();
        if let Some(members) = members {
            let AstNode::List(id) = *self.compiler.get_node(members) else {
                self.error("Invalid import members", members);
                return;
            };
            for &item in &self.compiler.lists[id.get()].items {
                match crate::modules::text(self.compiler, item) {
                    Ok(name) => items.push((name.into_bytes(), item)),
                    Err(_) => {
                        self.error("Import members must be strings", item);
                        return;
                    }
                }
            }
            // Space-separated members traverse submodules; bracketed members
            // select several exports from the same module.
            if !self.compiler.get_span_contents(members).starts_with(b"[") {
                while items.len() > 1 {
                    let (name, item) = items.remove(0);
                    let Some(&submodule) = exports.modules.get(&name) else {
                        self.error("Import path component is not an exported submodule", item);
                        return;
                    };
                    body = submodule;
                    let Some(next) = self.modules.get(&body).cloned() else {
                        self.error("Submodule has no exports", item);
                        return;
                    };
                    exports = next;
                }
            }
        }
        let mut import = crate::modules::Import {
            module: head_body,
            env_blocks,
            ..Default::default()
        };
        if members.is_none() {
            self.namespace_import(body, exports.name.clone(), &mut import);
            if !exports.constants.is_empty() {
                let name = String::from_utf8_lossy(&exports.name)
                    .replace('-', "_")
                    .into_bytes();
                let var = VarId::new(self.variables.len());
                self.variables.push(Variable { is_mutable: false });
                self.var_resolution.insert(module, var);
                let values = exports
                    .constants
                    .iter()
                    .filter_map(|(name, node)| {
                        self.var_resolution
                            .get(node)
                            .map(|var| (String::from_utf8_lossy(name).into_owned(), *var))
                    })
                    .collect();
                self.namespace_constants.insert(var, values);
                import.constants.insert(name, module);
            }
        } else {
            for (name, item) in items {
                if name == b"*" {
                    import
                        .unsupported
                        .extend(exports.unsupported_commands.values().cloned());
                    import
                        .unsupported
                        .extend(exports.unsupported_types.values().cloned());
                    for (name, &value) in &exports.declarations {
                        let name = if name == b"main" {
                            exports.name.clone()
                        } else {
                            name.clone()
                        };
                        import.declarations.insert(name, value);
                    }
                    for (name, &value) in &exports.runtime_commands {
                        import.runtime_commands.insert(
                            if name == b"main" {
                                exports.name.clone()
                            } else {
                                name.clone()
                            },
                            value,
                        );
                    }
                    import.constants.extend(exports.constants.clone());
                    import.types.extend(exports.types.clone());
                    for (name, &body) in &exports.modules {
                        self.namespace_import(body, name.clone(), &mut import);
                    }
                    continue;
                }
                let mut found = false;
                if let Some(reason) = exports
                    .unsupported_commands
                    .get(&name)
                    .or_else(|| exports.unsupported_types.get(&name))
                {
                    import.unsupported.push(reason.clone());
                    found = true;
                }
                if let Some(&value) = exports.declarations.get(&name) {
                    import.declarations.insert(
                        if name == b"main" {
                            exports.name.clone()
                        } else {
                            name.clone()
                        },
                        value,
                    );
                    found = true;
                }
                if let Some(&value) = exports.runtime_commands.get(&name) {
                    import.runtime_commands.insert(
                        if name == b"main" {
                            exports.name.clone()
                        } else {
                            name.clone()
                        },
                        value,
                    );
                    found = true;
                }
                if let Some(&value) = exports.constants.get(&name) {
                    import.constants.insert(name.clone(), value);
                    found = true;
                }
                if let Some(&value) = exports.types.get(&name) {
                    import.types.insert(name.clone(), value);
                    found = true;
                }
                if let Some(&value) = exports.modules.get(&name) {
                    self.namespace_import(value, name.clone(), &mut import);
                    found = true;
                }
                if !found {
                    self.error(
                        &format!(
                            "Module does not export `{}`",
                            String::from_utf8_lossy(&name)
                        ),
                        item,
                    );
                }
            }
        }
        for reason in &import.unsupported {
            self.error(reason, node);
        }
        if let Some(scope) = self.scope_stack.last() {
            let scope = &mut self.scope[scope.get()];
            for name in import.declarations.keys() {
                scope.runtime_commands.remove(name);
                scope.hidden_names.remove(name);
            }
            scope.decls.extend(import.declarations.clone());
            for name in import.runtime_commands.keys() {
                scope.decls.remove(name);
                scope.hidden_names.remove(name);
            }
            scope
                .runtime_commands
                .extend(import.runtime_commands.clone());
            scope.variables.extend(import.constants.clone());
            scope.type_decls.extend(import.types.clone());
            scope.modules.extend(import.modules.clone());
            scope.modules.insert(head_name, head_body);
        }
        self.imports.insert(node, import);
    }

    fn namespace_import(&self, body: NodeId, prefix: Vec<u8>, import: &mut crate::modules::Import) {
        let Some(exports) = self.modules.get(&body) else {
            return;
        };
        import
            .unsupported
            .extend(exports.unsupported_commands.values().cloned());
        import.modules.insert(prefix.clone(), body);
        for (name, &value) in &exports.declarations {
            let name = if name == b"main" {
                prefix.clone()
            } else {
                [prefix.as_slice(), b" ", name].concat()
            };
            import.declarations.insert(name, value);
        }
        for (name, &value) in &exports.runtime_commands {
            let name = if name == b"main" {
                prefix.clone()
            } else {
                [prefix.as_slice(), b" ", name].concat()
            };
            import.runtime_commands.insert(name, value);
        }
        for (name, &body) in &exports.modules {
            self.namespace_import(body, [prefix.as_slice(), b" ", name].concat(), import);
        }
    }

    /// Enter an existing scope frame, e.g., a block or a closure
    pub fn enter_existing_scope(&mut self, scope_id: ScopeId) {
        self.scope_stack.push(scope_id);
    }

    /// Enter a new scope frame, e.g., a block or a closure
    pub fn enter_scope(&mut self, node_id: NodeId) {
        self.scope.push(Frame::new(FrameType::Scope, node_id));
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
                self.scope_stack.truncate(pos);
                scope_id
            }
        }
    }

    pub fn define_variable(&mut self, var_name_id: NodeId, is_mutable: bool) {
        let var_name = self
            .compiler
            .synthetic_variable_names
            .get(&var_name_id)
            .map(Vec::as_slice)
            .unwrap_or_else(|| self.compiler.get_span_contents(var_name_id));
        let var_name = trim_var_name(var_name)
            .iter()
            .map(|&byte| if byte == b'-' { b'_' } else { byte })
            .collect();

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

    pub fn define_type_decl(&mut self, type_name_id: NodeId, type_decl: TypeDecl) {
        let type_name = self.compiler.get_span_contents(type_name_id).to_vec();

        let current_scope_id = self
            .scope_stack
            .last()
            .expect("internal error: missing scope frame id");

        self.scope[current_scope_id.get()]
            .type_decls
            .insert(type_name, type_name_id);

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
            if let Some(id) = self.scope[scope_id.get()].variables.get(var_name) {
                return Some(*id);
            }
        }

        None
    }

    pub fn find_type(&self, type_name: &[u8]) -> Option<NodeId> {
        for scope_id in self.scope_stack.iter().rev() {
            if let Some(id) = self.scope[scope_id.get()].type_decls.get(type_name) {
                return Some(*id);
            }
        }

        None
    }

    pub fn find_decl(&self, var_name: &[u8]) -> Option<NodeId> {
        // TODO: Deduplicate code with find_variable()
        for scope_id in self.scope_stack.iter().rev() {
            if self.scope[scope_id.get()].hidden_names.contains(var_name) {
                return None;
            }
            if let Some(id) = self.scope[scope_id.get()].decls.get(var_name) {
                return Some(*id);
            }
        }

        None
    }

    fn find_imported_command(&self, name: &[u8]) -> Option<BuiltinId> {
        for scope in self.scope_stack.iter().rev() {
            let frame = &self.scope[scope.get()];
            if frame.hidden_names.contains(name) {
                return None;
            }
            if let Some(id) = frame.runtime_commands.get(name) {
                return Some(*id);
            }
            if frame.decls.contains_key(name) {
                return None;
            }
        }
        None
    }

    fn activate_local_command(&mut self, name: NodeId) {
        let name = trim_decl_name(self.compiler.get_span_contents(name));
        if let Some(scope) = self.scope_stack.last() {
            self.scope[scope.get()].runtime_commands.remove(name);
        }
    }

    fn hide_name(&mut self, node: NodeId) {
        let name = trim_decl_name(self.compiler.get_span_contents(node)).to_vec();
        if let Some(scope) = self.scope_stack.last() {
            self.scope[scope.get()].hidden_names.insert(name);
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
