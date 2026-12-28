//! Runtime metadata and environment activation for locally resolved modules.
use super::RuntimeBindings;
use crate::{
    compiler::Compiler, errors::SourceError, id::NodeId, ir_generator::IrGenerator, parser::AstNode,
};
use nu_protocol::{
    BlockId, PipelineData, PipelineExecutionData, ShellError, Signature, Value,
    ast::Block,
    engine::{Call, Command, EngineState, Stack, StateWorkingSet},
};
use std::{collections::HashSet, path::PathBuf, sync::Arc};

#[derive(Clone)]
struct ActivateModule {
    name: String,
    blocks: Vec<(BlockId, Option<PathBuf>)>,
}
impl Command for ActivateModule {
    fn name(&self) -> &str {
        &self.name
    }
    fn signature(&self) -> Signature {
        Signature::build(&self.name)
    }
    fn description(&self) -> &str {
        "Activate locally compiled module environments"
    }
    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run_with_exit_status(engine, stack, call, input)
            .map(|o| o.body)
    }
    fn run_with_exit_status(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        _call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineExecutionData, ShellError> {
        for (block, path) in &self.blocks {
            let isolated = super::sources::isolated_engine(engine, *block)?;
            let engine = isolated.as_ref().unwrap_or(engine);
            let mut child = Stack::with_parent(Arc::new(stack.clone()));
            let mut guard = nu_engine::FileVarsGuard::new(engine, &mut child);
            if let Some(path) = path {
                guard.add_env_var(
                    "FILE_PWD".into(),
                    Value::string(
                        path.parent().unwrap_or(path).to_string_lossy(),
                        nu_protocol::Span::unknown(),
                    ),
                );
                guard.add_env_var(
                    "CURRENT_FILE".into(),
                    Value::string(path.to_string_lossy(), nu_protocol::Span::unknown()),
                );
            }
            let result = super::evaluate_block(engine, &mut guard, *block, PipelineData::empty())
                .and_then(|output| {
                    output.body.drain()?;
                    nu_protocol::process::check_exit_status_future(output.exit)?;
                    Ok(())
                });
            drop(guard);
            nu_engine::redirect_env(engine, stack, &child);
            result?;
        }
        Ok(PipelineExecutionData::empty())
    }
}
fn module_path(compiler: &Compiler, node: NodeId) -> Option<PathBuf> {
    let body = compiler.modules.get(&node)?.body?;
    let span = compiler.get_span(body);
    compiler
        .file_offsets
        .iter()
        .find(|(_, start, end)| *start <= span.start && span.end <= *end)
        .map(|(name, ..)| PathBuf::from(name))
        .filter(|p| p.is_file())
}
pub(super) fn allocate(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
) {
    for (index, ast) in compiler.ast_nodes.iter().enumerate() {
        if let AstNode::ExportEnv { block } = *ast {
            let body = *bindings
                .blocks
                .entry(block)
                .or_insert_with(|| working_set.add_block(Arc::new(Block::new())));
            working_set.enter_scope();
            let id = working_set.add_decl(Box::new(ActivateModule {
                name: format!("<local-export-env-{index}>"),
                blocks: vec![(body, None)],
            }));
            working_set.exit_scope();
            bindings.import_commands.insert(NodeId::new(index), id);
        }
    }
    for (&node, effect) in &compiler.import_effects {
        let mut seen = HashSet::new();
        let mut blocks = vec![];
        for &module in &effect.modules {
            if !seen.insert(module) {
                continue;
            }
            if let Some(info) = compiler.modules.get(&module) {
                let path = module_path(compiler, module);
                blocks.extend(
                    info.env_blocks
                        .iter()
                        .map(|block| (bindings.blocks[block], path.clone())),
                );
                blocks.extend(
                    info.runtime_env_blocks
                        .iter()
                        .map(|block| (*block, info.path.clone())),
                );
            }
        }
        working_set.enter_scope();
        let id = working_set.add_decl(Box::new(ActivateModule {
            name: format!("<local-use-{}>", node.get()),
            blocks,
        }));
        working_set.exit_scope();
        bindings.import_commands.insert(node, id);
    }
}
pub(super) fn register(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
) -> Result<(), Vec<SourceError>> {
    for ast in &compiler.ast_nodes {
        if let AstNode::ExportEnv { block: body } = *ast {
            let info = compiler
                .modules
                .values()
                .find(|m| m.env_blocks.contains(&body));
            let mut generator = IrGenerator::with_bindings(compiler, bindings);
            generator.generate_root(body);
            let mut block = Block::new();
            block.ir_block = Some(generator.finish()?);
            block.redirect_env = true;
            block.span = Some(bindings.span(compiler.get_span(body)));
            block.scope_bindings = info
                .and_then(|info| info.body)
                .and_then(|root| super::definitions::scope_bindings(compiler, bindings, root))
                .or_else(|| super::definitions::scope_bindings(compiler, bindings, body));
            *working_set.get_block_mut(bindings.blocks[&body]) = block;
        }
    }
    if let Some(types) = &compiler.type_info {
        for (index, ast) in compiler.ast_nodes.iter().enumerate() {
            if let AstNode::TypeAlias { name, ty } = *ast {
                working_set.enter_scope();
                let id = working_set.add_type_alias(nu_protocol::TypeAlias {
                    name: compiler.node_as_str(name).into(),
                    shape: super::runtime_type(compiler, types, types.node_types[ty.get()])
                        .to_shape(),
                    span: bindings.span(compiler.get_span(NodeId::new(index))),
                });
                working_set.exit_scope();
                bindings.type_aliases.insert(name, id);
            }
        }
    }
    let keys: Vec<_> = compiler.modules.keys().copied().collect();
    let mut active = HashSet::new();
    for node in keys {
        register_module(compiler, bindings, working_set, node, &mut active);
    }
    // Refresh lexical metadata now that aliases/modules have stable runtime IDs.
    for (&body, &id) in &bindings.blocks {
        if matches!(compiler.get_node(body), AstNode::Block(_)) {
            let scope = super::definitions::scope_bindings(compiler, bindings, body);
            working_set.get_block_mut(id).scope_bindings = scope.clone();
            if let Some(scope) = scope {
                bindings.scopes.insert(body, scope);
            }
        }
    }
    // Publish precisely the final lexical root scope. Allocated private declarations
    // remain addressable by stable IDs without becoming globally visible.
    if let Some(root) = compiler.root {
        for frame in compiler.scope.iter().filter(|f| f.node_id == root) {
            let mut decls = vec![];
            for (name, node) in &frame.decls {
                if frame.runtime_commands.contains_key(name)
                    || compiler
                        .decl_resolution
                        .get(node)
                        .is_some_and(|id| frame.hidden.local_commands.contains(id))
                {
                    continue;
                }
                if let Some(id) = compiler
                    .decl_resolution
                    .get(node)
                    .and_then(|id| bindings.declarations.get(id))
                {
                    decls.push((name.clone(), *id));
                }
            }
            for (name, id) in &frame.runtime_commands {
                if let Some(id) = bindings.builtins.get(id) {
                    if !frame.hidden.runtime_commands.contains(id) {
                        decls.push((name.clone(), *id));
                    }
                }
            }
            working_set.use_decls(decls);
            working_set.use_modules(
                frame
                    .modules
                    .iter()
                    .filter_map(|(name, node)| {
                        bindings.modules.get(node).map(|id| (name.clone(), *id))
                    })
                    .collect(),
            );
            working_set.use_variables(
                frame
                    .variables
                    .iter()
                    .filter_map(|(name, node)| {
                        compiler
                            .var_resolution
                            .get(node)
                            .and_then(|id| bindings.variables.get(id))
                            .map(|id| (name.clone(), *id))
                    })
                    .collect(),
            );
            let types = frame
                .type_decls
                .iter()
                .filter(|(name, _)| !frame.hidden.types.contains(*name))
                .filter_map(|(name, node)| {
                    runtime_type_id(compiler, bindings, working_set, *node)
                        .map(|id| (name.clone(), id))
                })
                .collect();
            working_set.use_type_aliases(types);
            for id in &frame.hidden.runtime_commands {
                working_set.last_overlay_mut().visibility.hide_decl_id(id);
            }
            for id in &frame.hidden.local_commands {
                if let Some(id) = bindings.declarations.get(id) {
                    working_set.last_overlay_mut().visibility.hide_decl_id(id);
                }
            }
            working_set.hide_type_aliases(&frame.hidden.types.iter().cloned().collect::<Vec<_>>());
        }
    }
    Ok(())
}
pub(super) fn runtime_type_id(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    working_set: &StateWorkingSet<'_>,
    node: NodeId,
) -> Option<nu_protocol::TypeAliasId> {
    if let Some(id) = compiler.runtime_type_aliases.get(&node) {
        return Some(*id);
    }
    if let Some(id) = bindings.type_aliases.get(&node) {
        return Some(*id);
    }
    // Imported module aliases retain their original runtime metadata.
    compiler
        .modules
        .values()
        .filter_map(|m| m.runtime_id.map(|id| (m, id)))
        .find_map(|(module, id)| {
            module
                .exports
                .type_decls
                .iter()
                .find(|(_, n)| **n == node)
                .and_then(|(name, _)| working_set.get_module(id).type_aliases.get(name).copied())
        })
}
fn register_module(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
    node: NodeId,
    active: &mut HashSet<NodeId>,
) -> Option<nu_protocol::ModuleId> {
    if let Some(id) = bindings.modules.get(&node) {
        return Some(*id);
    }
    let info = compiler.modules.get(&node)?;
    if let Some(id) = info.runtime_id {
        bindings.modules.insert(node, id);
        return Some(id);
    }
    if !active.insert(node) {
        return None;
    }
    let mut module =
        nu_protocol::Module::from_span(info.name.clone(), bindings.span(compiler.get_span(node)));
    for (name, target) in &info.exports.decls {
        if let Some(id) = compiler
            .decl_resolution
            .get(target)
            .and_then(|id| bindings.declarations.get(id))
        {
            if name == b"main" {
                module.main = Some(*id);
            } else {
                module.add_decl(name.clone(), *id);
            }
        }
    }
    for (name, target) in &info.exports.runtime_commands {
        if let Some(id) = bindings.builtins.get(target) {
            if name == b"main" {
                module.main = Some(*id);
            } else {
                module.add_decl(name.clone(), *id);
            }
        }
    }
    for (name, target) in &info.exports.variables {
        if let Some(id) = compiler
            .var_resolution
            .get(target)
            .and_then(|id| bindings.variables.get(id))
        {
            module.add_variable(name.clone(), *id);
        }
    }
    for (name, target) in &info.exports.type_decls {
        if let Some(id) = runtime_type_id(compiler, bindings, working_set, *target) {
            module.add_type_alias(name.clone(), id);
        }
    }
    for (name, target) in &info.exports.modules {
        if let Some(id) = register_module(compiler, bindings, working_set, *target, active) {
            module.add_submodule(name.clone(), id);
        }
    }
    for &body in &info.env_blocks {
        module.add_env_block(bindings.blocks[&body]);
    }
    if let Some(path) = module_path(compiler, node) {
        let file = working_set
            .files()
            .position(|file| file.name.as_ref() == path.to_string_lossy());
        if let Some(file) = file {
            module.file = Some((
                nu_protocol::parser_path::ParserPath::RealPath(path),
                nu_protocol::FileId::new(file),
            ));
        }
    }
    let name = String::from_utf8_lossy(&info.name);
    working_set.enter_scope();
    let id = working_set.add_module(&name, module, vec![]);
    working_set.exit_scope();
    bindings.modules.insert(node, id);
    active.remove(&node);
    Some(id)
}
