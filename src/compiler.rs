use crate::errors::SourceError;
use crate::id::{BuiltinId, DeclId, NodeId, ScopeId, TypeDeclId, TypeId, VarId};
use crate::parser::{
    AstNode, Attributes, Block, Call, InOutTypes, List, Match, Params, Pipeline, Record,
    StringInterp, Table, TypeArgs,
};
use crate::protocol::{Command, Declaration};
use crate::resolver::{CallResolution, Frame, NameBindings, TypeDecl, Variable};
use crate::typechecker::Types;
use std::collections::HashMap;

pub struct RollbackPoint {
    idx_span_start: usize,
    idx_nodes: usize,
    idx_errors: usize,
    idx_blocks: usize,
    idx_params: usize,
    idx_in_out_types: usize,
    idx_calls: usize,
    idx_attributes: usize,
    idx_lists: usize,
    idx_tables: usize,
    idx_records: usize,
    idx_matches: usize,
    idx_type_args: usize,
    token_pos: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

#[derive(Debug, PartialEq)]
pub struct Spanned<T> {
    pub item: T,
    pub span: Span,
}

impl<T> Spanned<T> {
    pub fn new(item: T, span: Span) -> Self {
        Spanned { item, span }
    }
}

#[derive(Clone)]
pub struct Compiler {
    /// Root of the most recently parsed source file.
    pub root: Option<NodeId>,
    // Core information, indexed by NodeId:
    pub spans: Vec<Span>,
    pub ast_nodes: Vec<AstNode>,
    pub node_types: Vec<TypeId>,
    /// Complete type information for the most recent typechecking pass.
    pub type_info: Option<Types>,
    // node_lifetimes: Vec<AllocationLifetime>,
    pub blocks: Vec<Block>,                // Blocks, indexed by BlockId
    pub params: Vec<Params>,               // Params, indexed by ParamsId
    pub in_out_types: Vec<InOutTypes>,     // InOutTypes, indexed by InOutTypesId
    pub calls: Vec<Call>,                  // Calls, indexed by CallId
    pub attributes: Vec<Attributes>,       // Attributes, indexed by AttributeId
    pub lists: Vec<List>,                  // Lists, indexed by ListId
    pub tables: Vec<Table>,                // Tables, indexed by TableId
    pub records: Vec<Record>,              // Records, indexed by RecordId
    pub matches: Vec<Match>,               // Matches, indexed by MatchId
    pub type_args: Vec<TypeArgs>,          // TypeArgs, indexed by TypeArgsId
    pub pipelines: Vec<Pipeline>,          // Pipelines, indexed by PipelineId
    pub string_interps: Vec<StringInterp>, // StringInterPolcations, indexed by StringInterpId
    pub source: Vec<u8>,
    pub file_offsets: Vec<(String, usize, usize)>, // fname, start, end

    // name bindings:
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
    /// Declarations (commands, aliases, externs), indexed by DeclId
    pub decls: Vec<Declaration>,
    /// Declaration NodeIds, indexed by DeclId
    pub decl_nodes: Vec<NodeId>,
    /// Mapping of decl's name node -> Command
    pub decl_resolution: HashMap<NodeId, DeclId>,
    /// Mapping of caller node -> Resolved callee node.
    pub call_resolution: HashMap<NodeId, CallResolution>,
    /// Runtime variables imported from a previously committed REPL submission.
    /// These locals are resolved normally but must reuse their existing engine
    /// variable IDs during IR registration.
    pub prebound_variables: HashMap<VarId, VarId>,
    /// Compile-time values keyed by local variable identity, including imported constants.
    pub constants: HashMap<VarId, nu_protocol::Value>,
    /// Expanded local syntax for type aliases visible in the supplied runtime.
    pub imported_type_aliases: HashMap<Vec<u8>, NodeId>,
    /// Read-only runtime metadata for explicit constant-command adapters.
    pub(crate) runtime_context: Option<std::sync::Arc<nu_protocol::engine::EngineState>>,

    /// Mapping of builtin's id-> Command
    pub builtins: Vec<Box<dyn Command>>,
    pub runtime_keywords: std::collections::HashSet<BuiltinId>,
    pub runtime_commands: HashMap<BuiltinId, nu_protocol::DeclId>,
    pub builtin_signatures: HashMap<BuiltinId, nu_protocol::Signature>,
    pub command_redirections:
        HashMap<BuiltinId, (Option<nu_protocol::OutDest>, Option<nu_protocol::OutDest>)>,
    pub builtins_map: HashMap<Vec<u8>, BuiltinId>,
    pub module_builtins: HashMap<Vec<u8>, BuiltinId>,
    /// Parse-time plugin imports, activated by the resolver in lexical order.
    pub prepared_plugin_imports: HashMap<NodeId, Vec<(Vec<u8>, BuiltinId)>>,
    /// Rendered help is metadata; asking for help never loads a plugin.
    pub plugin_use_help: HashMap<NodeId, String>,
    /// Locally parsed file bodies attached by strict source preparation.
    pub imported_modules: HashMap<Vec<u8>, NodeId>,
    pub modules: HashMap<NodeId, crate::modules::ModuleInfo>,
    pub import_effects: HashMap<NodeId, crate::modules::ImportEffect>,
    pub hidden_effects: HashMap<NodeId, crate::modules::FrameNames>,
    pub prepared_sources: HashMap<NodeId, crate::source_loading::LoadedSource>,
    pub imported_overlays: Option<crate::overlays::OverlaySession>,
    pub overlay_sessions: HashMap<NodeId, crate::overlays::OverlaySession>,
    pub overlay_effects: HashMap<NodeId, crate::overlays::OverlayEffect>,
    pub runtime_type_aliases: HashMap<NodeId, nu_protocol::TypeAliasId>,

    // Definitions:
    // indexed by FunId
    // pub functions: Vec<Function>,
    // indexed by TypeId
    // types: Vec<Type>,

    // Use/def
    // pub call_resolution: HashMap<NodeId, CallTarget>,
    pub errors: Vec<SourceError>,
}

impl Default for Compiler {
    fn default() -> Self {
        Self::new()
    }
}

impl Compiler {
    pub fn new() -> Self {
        let mut compiler = Self {
            root: None,
            spans: vec![],
            ast_nodes: vec![],
            node_types: vec![],
            type_info: None,
            blocks: vec![],
            params: vec![],
            in_out_types: vec![],
            calls: vec![],
            attributes: vec![],
            lists: vec![],
            tables: vec![],
            records: vec![],
            matches: vec![],
            type_args: vec![],
            pipelines: vec![],
            string_interps: vec![],
            source: vec![],
            file_offsets: vec![],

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
            prebound_variables: HashMap::new(),
            constants: HashMap::new(),
            imported_type_aliases: HashMap::new(),
            runtime_context: None,
            builtins: vec![],
            runtime_keywords: std::collections::HashSet::new(),
            runtime_commands: HashMap::new(),
            builtin_signatures: HashMap::new(),
            command_redirections: HashMap::new(),
            builtins_map: HashMap::new(),
            module_builtins: HashMap::new(),
            prepared_plugin_imports: HashMap::new(),
            plugin_use_help: HashMap::new(),
            prepared_sources: HashMap::new(),
            imported_overlays: None,
            overlay_sessions: HashMap::new(),
            overlay_effects: HashMap::new(),
            runtime_type_aliases: HashMap::new(),
            imported_modules: HashMap::new(),
            modules: HashMap::new(),
            import_effects: HashMap::new(),
            hidden_effects: HashMap::new(),

            // variables: vec![],
            // functions: vec![],
            // types: vec![],

            // call_resolution: HashMap::new(),
            errors: vec![],
        };
        compiler.register_builtins();
        compiler
    }

    /// Import visible commands, constants, and expanded type aliases from the
    /// engine that will execute this compiler. Query `span_offset()` before
    /// adding a source: imported type metadata owns local source spans too.
    pub fn with_engine(engine: &nu_protocol::engine::EngineState) -> Self {
        let mut compiler = Self::new();
        compiler.import_commands(engine);
        compiler.runtime_context = Some(std::sync::Arc::new(engine.clone()));
        let working_set = nu_protocol::engine::StateWorkingSet::new(engine);
        for name in working_set.list_variables() {
            let Some(runtime) = working_set.find_variable(name) else {
                continue;
            };
            let Some(value) = engine.get_constant(runtime) else {
                continue;
            };
            // $nu is addressed through the engine's reserved variable ID.
            if runtime == nu_protocol::NU_VARIABLE_ID {
                continue;
            }
            let name = name.strip_prefix(b"$").unwrap_or(name);
            compiler.seed_variable(name, runtime, false);
            let node = compiler.scope[0].variables[name];
            compiler
                .constants
                .insert(compiler.var_resolution[&node], value.clone());
        }
        let mut aliases = std::collections::BTreeMap::new();
        for overlay in engine.active_overlays(&[]) {
            for (name, id) in &overlay.type_aliases {
                if engine.find_type_alias(name, &[]) == Some(*id) {
                    aliases.insert(name.clone(), engine.get_type_alias(*id).shape.clone());
                }
            }
        }
        for (name, shape) in aliases {
            // The runtime stores a fully expanded shape. Parse its owned type
            // spelling through our grammar so record field NodeIds belong here.
            let source = format!(
                "type {} = {}\n",
                String::from_utf8_lossy(&name),
                annotation_type_source(&shape.to_type())
            );
            let offset = compiler.span_offset();
            compiler.add_file("<imported-type>", source.as_bytes());
            let (tokens, error) = crate::lexer::lex(source.as_bytes(), offset);
            if error.is_err() {
                continue;
            }
            let errors = compiler.errors.len();
            compiler = crate::parser::Parser::new(compiler, tokens).parse();
            if compiler.errors.len() == errors
                && let Some(root) = compiler.root
                && let Some(&declaration) = compiler.get_block(root).nodes.first()
                && let AstNode::TypeAlias { ty, .. } = *compiler.get_node(declaration)
            {
                compiler.imported_type_aliases.insert(name, ty);
            }
            compiler.errors.truncate(errors);
            compiler.root = None;
        }
        crate::modules::import_runtime(&mut compiler, engine);
        crate::overlays::import_runtime(&mut compiler, engine);
        compiler
    }

    pub fn import_commands(&mut self, engine: &nu_protocol::engine::EngineState) {
        for (name, id) in engine.get_decls_sorted(false) {
            if engine.find_decl(&name, &[]) != Some(id) {
                continue;
            }
            let command = engine.get_decl(id);
            let builtin = self.import_runtime_declaration(id, command);
            self.builtins_map.insert(name, builtin);
        }
        // File modules prefer the language's builtins over caller overrides.
        // Import only metadata; these fallback declarations remain invisible in
        // ordinary frontend scopes.
        for index in 0..engine.num_decls() {
            let id = nu_protocol::DeclId::new(index);
            let command = engine.get_decl(id);
            if matches!(
                command.command_type(),
                nu_protocol::engine::CommandType::Builtin
                    | nu_protocol::engine::CommandType::Keyword
            ) {
                let name = command.name().as_bytes().to_vec();
                let builtin = self
                    .builtins_map
                    .get(&name)
                    .copied()
                    .filter(|b| self.runtime_commands.get(b) == Some(&id))
                    .unwrap_or_else(|| self.import_runtime_declaration(id, command));
                self.module_builtins.insert(name, builtin);
            }
        }
    }

    /// Import executable metadata without making its name globally visible.
    /// Prepared plugin imports become visible through resolver scope frames.
    pub(crate) fn import_runtime_declaration(
        &mut self,
        id: nu_protocol::DeclId,
        command: &dyn nu_protocol::engine::Command,
    ) -> BuiltinId {
        let signature = command.signature();
        let builtin = BuiltinId::new(self.builtins.len());
        self.builtins
            .push(Box::new(crate::protocol::command::RuntimeCommand(
                signature.clone(),
            )));
        if command.is_keyword() {
            self.runtime_keywords.insert(builtin);
        }
        self.runtime_commands.insert(builtin, id);
        self.builtin_signatures.insert(builtin, signature);
        self.command_redirections
            .insert(builtin, command.pipe_redirection());
        builtin
    }

    pub fn print(&self) {
        let output = self.display_state();
        print!("{output}");
    }

    #[allow(clippy::format_collect)]
    pub fn display_state(&self) -> String {
        // TODO: This should say PARSER, not COMPILER
        let mut result = "==== COMPILER ====\n".to_string();

        fn display_items<T>(items: &[T], display_item: impl Fn(&T) -> String) -> String {
            if items.len() <= 7 {
                items
                    .iter()
                    .map(display_item)
                    .collect::<Vec<String>>()
                    .join(",")
            } else {
                let mut visible_items = Vec::with_capacity(5);
                visible_items.extend(items.iter().take(2).map(&display_item));
                visible_items.push("...".to_string());
                visible_items.extend(items[items.len() - 2..].iter().map(display_item));
                visible_items.join(",")
            }
        }

        fn display_nodes(nodes: &[NodeId]) -> String {
            display_items(nodes, |node_id| node_id.get().to_string())
        }

        fn display_node_pairs(pairs: &[(NodeId, NodeId)]) -> String {
            display_items(pairs, |(lhs, rhs)| format!("{}: {}", lhs.get(), rhs.get()))
        }

        for (idx, ast_node) in self.ast_nodes.iter().enumerate() {
            let sub_nodes_str = match ast_node {
                AstNode::Block(block_id) => Some(display_nodes(&self.blocks[block_id.get()].nodes)),
                AstNode::TypeArgs(type_args_id) => {
                    Some(display_nodes(&self.type_args[type_args_id.get()].args))
                }
                AstNode::Params(params_id) => {
                    Some(display_nodes(&self.params[params_id.get()].nodes))
                }
                AstNode::InOutTypes(in_out_types_id) => Some(display_nodes(
                    &self.in_out_types[in_out_types_id.get()].nodes,
                )),
                AstNode::Call(call_id) => Some(display_nodes(&self.calls[call_id.get()].parts)),
                AstNode::List(list_id) => Some(display_nodes(&self.lists[list_id.get()].items)),
                AstNode::Table(table_id) => {
                    let table = &self.tables[table_id.get()];
                    let row_count = table.cols.first().map_or(0, Vec::len);
                    let rows: Vec<usize> = (0..row_count).collect();
                    Some(format!(
                        "header: {}, rows: {}",
                        table.header.get(),
                        display_items(&rows, |&row| {
                            let cells: Vec<NodeId> =
                                table.cols.iter().map(|col| col[row]).collect();
                            format!("[{}]", display_nodes(&cells))
                        })
                    ))
                }
                AstNode::Record(record_id) => {
                    let record = &self.records[record_id.get()];
                    Some(format!("pairs: {}", display_node_pairs(&record.pairs)))
                }
                AstNode::Match(match_id) => {
                    let match_node = &self.matches[match_id.get()];
                    Some(format!(
                        "target: {}, arms: {}",
                        match_node.target.get(),
                        display_node_pairs(&match_node.match_arms)
                    ))
                }
                AstNode::Pipeline(pipeline_id) => {
                    Some(display_nodes(&self.pipelines[pipeline_id.get()].nodes))
                }
                _ => None,
            };

            match sub_nodes_str {
                Some(sub_nodes) if sub_nodes.is_empty() => result.push_str(&format!(
                    "{}: {:?} ({} to {}) - sub_nodes is empty",
                    idx, ast_node, self.spans[idx].start, self.spans[idx].end
                )),
                Some(sub_nodes) => result.push_str(&format!(
                    "{}: {:?} ({} to {}) - sub_nodes: {}",
                    idx, ast_node, self.spans[idx].start, self.spans[idx].end, sub_nodes
                )),
                None => result.push_str(&format!(
                    "{}: {:?} ({} to {})",
                    idx, ast_node, self.spans[idx].start, self.spans[idx].end
                )),
            }

            if matches!(
                ast_node,
                AstNode::Name | AstNode::Variable | AstNode::Int | AstNode::Float | AstNode::String
            ) {
                result.push_str(&format!(
                    " \"{}\"",
                    String::from_utf8_lossy(self.get_span_contents(NodeId::new(idx)))
                ));
            }

            result.push('\n');
        }

        if !self.errors.is_empty() {
            result.push_str("==== COMPILER ERRORS ====\n");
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

    pub fn merge_name_bindings(&mut self, name_bindings: NameBindings) {
        // The resolver owns a complete replacement of the seeded arenas. Extending
        // them would duplicate imported module anchors and invalidate local IDs.
        let existing = std::mem::take(&mut self.errors);
        self.replace_name_bindings(name_bindings);
        self.errors.splice(0..0, existing);
    }

    /// Replace name bindings after resolving a compiler seeded with prior
    /// committed frontend state. Unlike `merge_name_bindings`, this does not
    /// duplicate the seeded frames and IDs.
    pub fn replace_name_bindings(&mut self, name_bindings: NameBindings) {
        self.scope = name_bindings.scope;
        self.scope_stack = name_bindings.scope_stack;
        self.variables = name_bindings.variables;
        self.var_resolution = name_bindings.var_resolution;
        self.type_decls = name_bindings.type_decls;
        self.type_resolution = name_bindings.type_resolution;
        self.decls = name_bindings.decls;
        self.decl_nodes = name_bindings.decl_nodes;
        self.decl_resolution = name_bindings.decl_resolution;
        self.call_resolution = name_bindings.call_resolution;
        self.constants = name_bindings.constants;
        self.modules = name_bindings.modules;
        self.import_effects = name_bindings.import_effects;
        self.hidden_effects = name_bindings.hidden_effects;
        self.overlay_sessions = name_bindings.overlay_sessions;
        self.overlay_effects = name_bindings.overlay_effects;
        self.errors = name_bindings.errors;
    }

    /// Seed one visible variable from a committed runtime session. The
    /// synthetic node is only a resolver anchor; the submitted source owns all
    /// executable syntax and runtime mappings remain explicit.
    pub fn seed_variable(&mut self, name: &[u8], runtime: VarId, mutable: bool) {
        use crate::resolver::FrameType;

        if let Some(&node) = self
            .scope
            .first()
            .and_then(|scope| scope.variables.get(name))
            && self.prebound_variables.get(&self.var_resolution[&node]) == Some(&runtime)
        {
            return;
        }
        if self.scope.is_empty() {
            let anchor = NodeId::new(self.ast_nodes.len());
            self.ast_nodes.push(AstNode::Variable);
            self.spans.push(Span::new(0, 0));
            self.scope.push(Frame::new(FrameType::Scope, anchor));
        }
        let anchor = NodeId::new(self.ast_nodes.len());
        self.ast_nodes.push(AstNode::Variable);
        self.spans.push(Span::new(0, 0));
        let local = VarId::new(self.variables.len());
        self.variables.push(Variable {
            is_mutable: mutable,
        });
        self.var_resolution.insert(anchor, local);
        self.prebound_variables.insert(local, runtime);
        self.scope[0].variables.insert(name.to_vec(), anchor);
    }

    pub fn merge_types(&mut self, types: Types) {
        // Each pass checks the full AST arena. Appending would break NodeId
        // indexing after the second pass and leave old inferred types in place.
        self.node_types.clone_from(&types.node_types);
        self.errors.extend(types.errors.iter().cloned());
        self.type_info = Some(types);
    }

    pub fn add_file(&mut self, fname: &str, contents: &[u8]) {
        let span_offset = self.source.len();

        self.file_offsets
            .push((fname.to_string(), span_offset, span_offset + contents.len()));

        self.source.extend_from_slice(contents);
    }

    pub fn span_offset(&self) -> usize {
        self.source.len()
    }

    pub fn get_node(&self, node_id: NodeId) -> &AstNode {
        &self.ast_nodes[node_id.get()]
    }

    pub fn get_node_mut(&mut self, node_id: NodeId) -> &mut AstNode {
        &mut self.ast_nodes[node_id.get()]
    }

    pub fn push_node(&mut self, ast_node: AstNode) -> NodeId {
        self.ast_nodes.push(ast_node);

        NodeId::new(self.ast_nodes.len() - 1)
    }

    pub fn get_rollback_point(&self, token_pos: usize) -> RollbackPoint {
        RollbackPoint {
            idx_span_start: self.spans.len(),
            idx_nodes: self.ast_nodes.len(),
            idx_errors: self.errors.len(),
            idx_blocks: self.blocks.len(),
            idx_params: self.params.len(),
            idx_in_out_types: self.in_out_types.len(),
            idx_calls: self.calls.len(),
            idx_attributes: self.attributes.len(),
            idx_lists: self.lists.len(),
            idx_tables: self.tables.len(),
            idx_records: self.records.len(),
            idx_matches: self.matches.len(),
            idx_type_args: self.type_args.len(),
            token_pos,
        }
    }

    pub fn apply_compiler_rollback(&mut self, rbp: RollbackPoint) -> usize {
        self.blocks.truncate(rbp.idx_blocks);
        self.params.truncate(rbp.idx_params);
        self.in_out_types.truncate(rbp.idx_in_out_types);
        self.calls.truncate(rbp.idx_calls);
        self.attributes.truncate(rbp.idx_attributes);
        self.lists.truncate(rbp.idx_lists);
        self.tables.truncate(rbp.idx_tables);
        self.records.truncate(rbp.idx_records);
        self.matches.truncate(rbp.idx_matches);
        self.type_args.truncate(rbp.idx_type_args);
        self.ast_nodes.truncate(rbp.idx_nodes);
        self.errors.truncate(rbp.idx_errors);
        self.spans.truncate(rbp.idx_span_start);

        rbp.token_pos
    }

    /// Get span of node
    pub fn get_span(&self, node_id: NodeId) -> Span {
        *self
            .spans
            .get(node_id.get())
            .expect("internal error: missing span of node")
    }

    /// Get the source contents of a span of a node
    pub fn get_span_contents(&self, node_id: NodeId) -> &[u8] {
        let span = self.get_span(node_id);
        self.source
            .get(span.start..span.end)
            .expect("internal error: missing source of span")
    }

    /// Get the source contents of a span
    pub fn get_span_contents_manual(&self, span_start: usize, span_end: usize) -> &[u8] {
        self.source
            .get(span_start..span_end)
            .expect("internal error: missing source of span")
    }

    /// Get the source contents of a node
    pub fn node_as_str(&self, node_id: NodeId) -> &str {
        std::str::from_utf8(self.get_span_contents(node_id))
            .expect("internal error: expected utf8 string")
    }

    /// Get the source contents of a node as i64
    pub fn node_as_i64(&self, node_id: NodeId) -> i64 {
        self.node_as_str(node_id)
            .parse::<i64>()
            .expect("internal error: expected i64")
    }

    /// Get node as a block
    pub fn get_block(&self, node_id: NodeId) -> &Block {
        let AstNode::Block(block_id) = self.ast_nodes[node_id.get()] else {
            unreachable!(
                "internal error: expected block, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        &self.blocks[block_id.get()]
    }

    pub fn get_params(&self, node_id: NodeId) -> &Params {
        let AstNode::Params(params_id) = self.ast_nodes[node_id.get()] else {
            unreachable!(
                "internal error: expected params, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        &self.params[params_id.get()]
    }

    pub fn get_in_out_types(&self, node_id: NodeId) -> &InOutTypes {
        let AstNode::InOutTypes(in_out_types_id) = self.ast_nodes[node_id.get()] else {
            unreachable!(
                "internal error: expected in_out_types, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        &self.in_out_types[in_out_types_id.get()]
    }

    pub fn get_call(&self, node_id: NodeId) -> &Call {
        let (AstNode::Call(call_id)
        | AstNode::PluginUse(call_id)
        | AstNode::Run {
            arguments: call_id, ..
        }) = self.ast_nodes[node_id.get()]
        else {
            unreachable!(
                "internal error: expected call, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        &self.calls[call_id.get()]
    }

    pub fn get_attributes(&self, node_id: NodeId) -> &Attributes {
        let AstNode::Def { attributes, .. } = self.ast_nodes[node_id.get()] else {
            unreachable!(
                "internal error: expected def, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        let Some(attributes) = attributes else {
            unreachable!("internal error: expected def attributes to exist");
        };
        &self.attributes[attributes.get()]
    }

    pub fn get_attributes_opt(&self, node_id: NodeId) -> Option<&Attributes> {
        let AstNode::Def { attributes, .. } = self.ast_nodes[node_id.get()] else {
            unreachable!(
                "internal error: expected def, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        attributes.map(|attribute_id| &self.attributes[attribute_id.get()])
    }

    pub fn get_list(&self, node_id: NodeId) -> &List {
        let AstNode::List(list_id) = self.ast_nodes[node_id.get()] else {
            unreachable!(
                "internal error: expected list, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        &self.lists[list_id.get()]
    }

    pub fn get_table(&self, node_id: NodeId) -> &Table {
        let AstNode::Table(table_id) = self.ast_nodes[node_id.get()] else {
            unreachable!(
                "internal error: expected table, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        &self.tables[table_id.get()]
    }

    pub fn get_record(&self, node_id: NodeId) -> &Record {
        let AstNode::Record(record_id) = self.ast_nodes[node_id.get()] else {
            unreachable!(
                "internal error: expected record, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        &self.records[record_id.get()]
    }

    pub fn get_match(&self, node_id: NodeId) -> &Match {
        let AstNode::Match(match_id) = self.ast_nodes[node_id.get()] else {
            unreachable!(
                "internal error: expected match, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        &self.matches[match_id.get()]
    }

    pub fn get_type_args(&self, node_id: NodeId) -> &TypeArgs {
        let AstNode::TypeArgs(type_args_id) = self.ast_nodes[node_id.get()] else {
            unreachable!(
                "internal error: expected type args, got '{:?}'",
                self.ast_nodes[node_id.get()]
            );
        };
        &self.type_args[type_args_id.get()]
    }

    fn register_builtins(&mut self) {
        use crate::protocol::command::{Def, Use};

        let builtins: Vec<Box<dyn Command>> = vec![Box::new(Def), Box::new(Use)];
        for builtin_cmd in builtins {
            let name = builtin_cmd.name().as_bytes().to_vec();
            self.builtins.push(builtin_cmd);
            let id = BuiltinId::new(self.builtins.len() - 1);
            self.builtins_map.insert(name, id);
        }
    }

    pub fn find_builtin(&self, name: &[u8]) -> Option<BuiltinId> {
        self.builtins_map.get(name).copied()
    }
}

pub(crate) fn annotation_type_source(ty: &nu_protocol::Type) -> String {
    match ty {
        nu_protocol::Type::Record(fields) | nu_protocol::Type::Table(fields) => {
            let kind = if matches!(ty, nu_protocol::Type::Record(_)) {
                "record"
            } else {
                "table"
            };
            let fields = fields
                .iter()
                .map(|(name, ty)| format!("{name}: {}", annotation_type_source(ty)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{kind}<{fields}>")
        }
        nu_protocol::Type::List(inner) => format!("list<{}>", annotation_type_source(inner)),
        nu_protocol::Type::OneOf(types) => format!(
            "oneof<{}>",
            types
                .iter()
                .map(annotation_type_source)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => ty.to_string(),
    }
}
