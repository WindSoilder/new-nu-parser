//! Prepare plugin declarations with this frontend before name resolution.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use crate::{
    compiler::Compiler,
    errors::SourceError,
    id::NodeId,
    ir_generator::{literal, source_error},
    parser::AstNode,
};
use nu_protocol::{
    DeclId, Span,
    engine::{Stack, StateWorkingSet},
};

/// Prepare parse-time imports after parsing and before resolution.
///
/// Reuse this working set for IR registration and merge only after all frontend
/// stages succeed. Imported signatures retain their runtime IDs while resolver
/// scope frames activate their names at the original import statement.
/// Relative paths use a named source file's directory, falling back to the
/// shell working directory for synthetic command/REPL sources.
pub fn prepare(
    compiler: &mut Compiler,
    working_set: &mut StateWorkingSet<'_>,
) -> Result<(), Vec<SourceError>> {
    prepare_impl(compiler, working_set, None)
}

/// Prepare imports using the host's current environment and working directory.
/// REPL hosts should use this entry point after runtime changes to `$env.PWD`
/// or `$env.NU_PLUGIN_DIRS`, rather than the engine's startup environment.
pub fn prepare_with_stack(
    compiler: &mut Compiler,
    working_set: &mut StateWorkingSet<'_>,
    stack: &Stack,
) -> Result<(), Vec<SourceError>> {
    prepare_impl(compiler, working_set, Some(stack))
}

fn prepare_impl(
    compiler: &mut Compiler,
    working_set: &mut StateWorkingSet<'_>,
    stack: Option<&Stack>,
) -> Result<(), Vec<SourceError>> {
    if !compiler.errors.is_empty() {
        return Err(compiler.errors.clone());
    }
    if !compiler
        .ast_nodes
        .iter()
        .any(|node| matches!(node, AstNode::PluginUse(_)))
    {
        return Ok(());
    }
    let Some(root) = compiler.root else {
        return Ok(());
    };
    let mut resolver = crate::resolver::Resolver::new(compiler);
    resolver.resolve();
    let constants = resolver.to_name_bindings();
    let mut preparation = Preparation {
        constants,
        compiler,
        working_set,
        errors: Vec::new(),
        local_commands: Vec::new(),
        stack,
    };
    preparation.walk(root, true, true);
    if preparation.errors.is_empty() {
        Ok(())
    } else {
        Err(preparation.errors)
    }
}

struct Preparation<'a, 'b, 'c> {
    compiler: &'a mut Compiler,
    constants: crate::resolver::NameBindings,
    working_set: &'b mut StateWorkingSet<'c>,
    errors: Vec<SourceError>,
    local_commands: Vec<HashSet<String>>,
    stack: Option<&'a Stack>,
}

impl Preparation<'_, '_, '_> {
    fn walk(&mut self, node: NodeId, statement: bool, root: bool) {
        match *self.compiler.get_node(node) {
            AstNode::Block(id) => {
                if !root {
                    self.working_set.enter_scope();
                }
                let nodes = self.compiler.blocks[id.get()].nodes.clone();
                let locals = nodes
                    .iter()
                    .filter_map(|&node| {
                        let node = crate::modules::declaration(self.compiler, node);
                        let name = match *self.compiler.get_node(node) {
                            AstNode::Def { name, .. } | AstNode::Extern { name, .. } => name,
                            AstNode::Alias { new_name, .. } => new_name,
                            _ => return None,
                        };
                        literal::string(self.compiler.node_as_str(name)).ok()
                    })
                    .collect();
                self.local_commands.push(locals);
                for child in nodes {
                    self.walk(child, true, false);
                }
                self.local_commands.pop();
                if !root {
                    self.working_set.exit_scope();
                }
            }
            AstNode::Statement(inner) => self.walk(inner, statement, false),
            AstNode::PipeElement { expr, redirection } => {
                self.walk(expr, statement && redirection.is_none(), false);
                if let Some(redirection) = redirection {
                    self.walk(redirection, false, false);
                }
            }
            AstNode::PluginUse(id) => {
                let is_import = !self
                    .local_commands
                    .iter()
                    .rev()
                    .any(|names| names.contains("plugin use"))
                    && self
                        .working_set
                        .find_decl(b"plugin use")
                        .is_some_and(|id| self.working_set.get_decl(id).is_keyword());
                if is_import {
                    if !statement {
                        self.errors.push(source_error(node,
                            "plugin use must be a standalone statement without a pipeline or redirection"));
                    } else if let Err(error) = self.prepare_import(node) {
                        self.errors.push(error);
                    }
                } else {
                    // A local command named `plugin use` keeps its ordinary
                    // command semantics; the parser still owns import syntax.
                    self.compiler.ast_nodes[node.get()] = AstNode::Call(id);
                    for child in self.compiler.calls[id.get()].parts.clone() {
                        self.walk(child, false, false);
                    }
                }
            }
            _ => {
                for child in children(self.compiler, node) {
                    self.walk(child, false, false);
                }
            }
        }
    }

    fn prepare_import(&mut self, node: NodeId) -> Result<(), SourceError> {
        let parts = self.compiler.get_call(node).parts.clone();
        let arguments = &parts[2..];
        if arguments
            .iter()
            .any(|&argument| match *self.compiler.get_node(argument) {
                AstNode::FlagLong(name) => self.compiler.node_as_str(name) == "help",
                AstNode::FlagShort(name) => self.compiler.node_as_str(name) == "h",
                _ => false,
            })
        {
            let id = self
                .working_set
                .find_decl(b"plugin use")
                .expect("checked keyword");
            let help = nu_engine::get_full_help(
                self.working_set.get_decl(id),
                self.working_set.permanent(),
                &mut Stack::new(),
                Span::unknown(),
            );
            self.compiler.plugin_use_help.insert(node, help);
            return Ok(());
        }

        let mut name = None;
        let mut registry_path = None;
        let mut index = 0;
        while index < arguments.len() {
            let argument = arguments[index];
            match *self.compiler.get_node(argument) {
                AstNode::FlagLong(flag) if self.compiler.node_as_str(flag) == "plugin-config" => {
                    if registry_path.is_some() {
                        return Err(source_error(
                            argument,
                            "--plugin-config was provided more than once",
                        ));
                    }
                    index += 1;
                    let value = arguments.get(index).copied().ok_or_else(|| {
                        source_error(argument, "--plugin-config requires a registry path")
                    })?;
                    registry_path = Some(self.constant_string(value)?);
                }
                AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_) => {
                    return Err(source_error(argument, "Unknown plugin use flag"));
                }
                _ => {
                    if name.is_some() {
                        return Err(source_error(
                            argument,
                            "plugin use accepts one plugin name or filename",
                        ));
                    }
                    name = Some(self.constant_string(argument)?);
                }
            }
            index += 1;
        }
        let name = name
            .ok_or_else(|| source_error(node, "plugin use requires a plugin name or filename"))?;
        let cwd = self
            .working_set
            .permanent()
            .cwd(self.stack)
            .map_err(|error| source_error(node, error.to_string()))?
            .into_std_path_buf();
        let cwd = self.source_directory(node, &cwd);
        let registry_path = registry_path.map(|path| nu_path::expand_path_with(path, &cwd, true))
            .or_else(|| self.working_set.permanent().plugin_path.clone())
            .ok_or_else(|| source_error(node,
                "Plugin registry file not set; pass --plugin-config or configure a registry at startup"))?;
        let registry = crate::plugins::read_registry(&registry_path, None)
            .map_err(|error| source_error(node, error.to_string()))?;
        let directories = self.plugin_directories();
        let filename = nu_path::locate_in_dirs(&name, &cwd, || &directories)
            .unwrap_or_else(|_| nu_path::expand_path_with(&name, &cwd, true));
        let item = registry
            .plugins
            .iter()
            .find(|item| item.name == name || item.filename == filename)
            .ok_or_else(|| {
                source_error(
                    node,
                    format!(
                        "Plugin `{name}` was not found in {}",
                        registry_path.display()
                    ),
                )
            })?;
        let before = self.working_set.num_decls();
        nu_plugin_engine::load_plugin_registry_item(self.working_set, item, None)
            .map_err(|error| source_error(node, error.to_string()))?;
        let after = self.working_set.num_decls();
        crate::plugins::wrap_plugin_declarations(self.working_set, before..after);
        let mut imports = Vec::new();
        for index in before..after {
            let id = DeclId::new(index);
            let command = self.working_set.get_decl(id);
            let name = command.name().as_bytes().to_vec();
            let builtin = self.compiler.import_runtime_declaration(id, command);
            imports.push((name, builtin));
        }
        self.compiler.prepared_plugin_imports.insert(node, imports);
        Ok(())
    }

    fn constant_string(&self, node: NodeId) -> Result<String, SourceError> {
        crate::const_eval::evaluate(
            self.compiler,
            node,
            &self.constants.var_resolution,
            &self.constants.constants,
            &self.constants.call_resolution,
        )
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .map_err(|error| source_error(node, error.to_string()))
        })
        .map_err(|error| {
            source_error(
                node,
                format!(
                    "plugin use requires constant or literal name/path arguments: {}",
                    error.message
                ),
            )
        })
    }

    fn plugin_directories(&self) -> Vec<PathBuf> {
        let constant = self
            .working_set
            .find_variable(b"$NU_PLUGIN_DIRS")
            .and_then(|id| self.working_set.get_constant(id).ok());
        let environment = self.stack.map_or_else(
            || self.working_set.get_env_var("NU_PLUGIN_DIRS"),
            |stack| stack.get_env_var(self.working_set.permanent(), "NU_PLUGIN_DIRS"),
        );
        constant
            .into_iter()
            .chain(environment)
            .filter_map(|value| value.as_list().ok())
            .flatten()
            .filter_map(|value| value.as_str().ok().map(PathBuf::from))
            .collect()
    }

    fn source_directory(&self, node: NodeId, shell_cwd: &Path) -> PathBuf {
        let span = self.compiler.get_span(node);
        self.compiler
            .file_offsets
            .iter()
            .find(|(_, start, end)| *start <= span.start && span.start < *end)
            .filter(|(name, _, _)| !name.starts_with('<') && !name.starts_with("repl_entry #"))
            .and_then(|(name, _, _)| Path::new(name).parent())
            .filter(|parent| !parent.as_os_str().is_empty())
            .map_or_else(
                || shell_cwd.to_path_buf(),
                |parent| nu_path::expand_path_with(parent, shell_cwd, true),
            )
    }
}

/// Children in source evaluation order. Blocks establish lexical import scopes.
fn children(compiler: &Compiler, node: NodeId) -> Vec<NodeId> {
    if let Some(source) = compiler.prepared_sources.get(&node) {
        return vec![source.root];
    }
    match *compiler.get_node(node) {
        AstNode::Module { block, .. } => block.into_iter().collect(),
        AstNode::Overlay(action) => action.children(),
        AstNode::Export(inner) => inner.into_iter().collect(),
        AstNode::ExportEnv { block } => vec![block],
        AstNode::Def {
            attributes,
            params,
            block,
            ..
        } => attributes
            .into_iter()
            .flat_map(|id| compiler.attributes[id.get()].nodes.clone())
            .chain([params, block])
            .collect(),
        AstNode::Closure { params, block } => params.into_iter().chain([block]).collect(),
        AstNode::Extern { params, .. } => vec![params],
        // Alias templates must not perform an import merely by being declared.
        AstNode::Alias { .. } => vec![],
        AstNode::Let { initializer, .. } | AstNode::Const { initializer, .. } => vec![initializer],
        AstNode::Collect { closure, .. } => closure.into_iter().collect(),
        AstNode::Where { predicate } | AstNode::Not(predicate) => vec![predicate],
        AstNode::RowCondition { block, .. } => vec![block],
        AstNode::Call(id) => compiler.calls[id.get()].parts.clone(),
        AstNode::While { condition, block } => vec![condition, block],
        AstNode::For { range, block, .. } => vec![range, block],
        AstNode::Loop { block } => vec![block],
        AstNode::If {
            condition,
            then_block,
            else_block,
        } => [condition, then_block]
            .into_iter()
            .chain(else_block)
            .collect(),
        AstNode::Try {
            try_block,
            catch_block,
            finally_block,
        } => [try_block]
            .into_iter()
            .chain(catch_block)
            .chain(finally_block)
            .collect(),
        AstNode::Match(id) => {
            let match_ = &compiler.matches[id.get()];
            [match_.target]
                .into_iter()
                .chain(
                    match_
                        .match_arms
                        .iter()
                        .flat_map(|&(pattern, body)| [pattern, body]),
                )
                .collect()
        }
        AstNode::Pipeline(id) => compiler.pipelines[id.get()].nodes.clone(),
        AstNode::List(id) => compiler.lists[id.get()].items.clone(),
        AstNode::Record(id) => compiler.records[id.get()]
            .pairs
            .iter()
            .flat_map(|&(key, value)| [key, value])
            .collect(),
        AstNode::Table(id) => {
            let table = &compiler.tables[id.get()];
            [table.header]
                .into_iter()
                .chain(table.cols.iter().flatten().copied())
                .collect()
        }
        AstNode::StringInterp(id) => compiler.string_interps[id.get()].parts.clone(),
        AstNode::Params(id) => compiler.params[id.get()].nodes.clone(),
        AstNode::PosParam { default, .. } | AstNode::FlagParam { default, .. } => {
            default.into_iter().collect()
        }
        AstNode::BinaryOp { lhs, rhs, .. } | AstNode::Range { lhs, rhs } => vec![lhs, rhs],
        AstNode::NamedValue { value, .. } => vec![value],
        AstNode::Return(value) | AstNode::Exit { code: value, .. } => value.into_iter().collect(),
        AstNode::Spread(value)
        | AstNode::MemberAccess { target: value, .. }
        | AstNode::OutRedirect { target: value, .. }
        | AstNode::ErrRedirect { target: value, .. }
        | AstNode::OutErrRedirect { target: value, .. } => vec![value],
        _ => vec![],
    }
}
