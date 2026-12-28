//! Local module/export tables. All IDs in these tables belong to this frontend.
use crate::{
    compiler::{Compiler, Span},
    id::NodeId,
    parser::AstNode,
    resolver::{Frame, FrameType},
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
pub struct ModuleInfo {
    pub name: Vec<u8>,
    pub exports: Frame,
    pub body: Option<NodeId>,
    pub env_blocks: Vec<NodeId>,
    pub runtime_env_blocks: Vec<nu_protocol::BlockId>,
    pub path: Option<std::path::PathBuf>,
    pub runtime_id: Option<nu_protocol::ModuleId>,
}
impl ModuleInfo {
    pub fn new(name: Vec<u8>, node: NodeId, body: Option<NodeId>) -> Self {
        Self {
            name,
            exports: Frame::new(FrameType::Scope, node),
            body,
            env_blocks: vec![],
            runtime_env_blocks: vec![],
            path: None,
            runtime_id: None,
        }
    }
}
#[derive(Clone, Debug, Default)]
pub struct ImportEffect {
    pub modules: Vec<NodeId>,
    pub introduced: FrameNames,
}
#[derive(Clone, Debug, Default)]
pub struct FrameNames {
    pub commands: HashSet<Vec<u8>>,
    pub local_commands: HashSet<crate::id::DeclId>,
    pub runtime_commands: HashSet<nu_protocol::DeclId>,
    pub used_local_commands: HashSet<crate::id::DeclId>,
    pub used_runtime_commands: HashSet<nu_protocol::DeclId>,
    pub variables: HashSet<Vec<u8>>,
    pub types: HashSet<Vec<u8>>,
    pub modules: HashSet<Vec<u8>>,
}
pub fn declaration(compiler: &Compiler, node: NodeId) -> NodeId {
    match *compiler.get_node(node) {
        AstNode::Export(Some(inner)) => inner,
        AstNode::Statement(inner) | AstNode::PipeElement { expr: inner, .. } => {
            declaration(compiler, inner)
        }
        _ => node,
    }
}
pub fn text(compiler: &Compiler, node: NodeId) -> Vec<u8> {
    let source = compiler.node_as_str(node);
    let text = if matches!(compiler.get_node(node), AstNode::RawString) {
        crate::ir_generator::literal::raw_string(source)
    } else {
        crate::ir_generator::literal::string(source)
    };
    text.unwrap_or_else(|_| source.to_owned()).into_bytes()
}
pub fn variable_namespace(name: &[u8]) -> Vec<u8> {
    name.iter()
        .map(|byte| {
            if b".[({+-*^%/=!<>&|".contains(byte) {
                b'_'
            } else {
                *byte
            }
        })
        .collect()
}
pub fn file_module_name(path: &std::path::Path) -> Vec<u8> {
    if path.file_stem().is_some_and(|stem| stem == "mod") {
        path.parent()
            .and_then(|p| p.file_name())
            .unwrap_or_default()
            .as_encoded_bytes()
            .to_vec()
    } else {
        path.file_stem()
            .unwrap_or_default()
            .as_encoded_bytes()
            .to_vec()
    }
}
pub fn import_runtime(compiler: &mut Compiler, engine: &nu_protocol::engine::EngineState) {
    let mut cache = HashMap::new();
    let mut visible = HashMap::new();
    for overlay in engine.active_overlays(&[]) {
        if let Some(metadata) = crate::overlays::metadata_frame(engine, overlay) {
            visible.extend(
                metadata
                    .submodules
                    .iter()
                    .map(|(name, id)| (name.clone(), *id)),
            );
        } else {
            visible.extend(
                overlay
                    .modules
                    .iter()
                    .filter(|(name, _)| name.as_slice() != crate::overlays::ORIGIN_KEY)
                    .map(|(name, id)| (name.clone(), *id)),
            );
        }
    }
    for (name, id) in visible {
        let node = import_one(compiler, engine, id, &mut cache);
        compiler.imported_modules.insert(name, node);
    }
}
pub(crate) fn import_one(
    compiler: &mut Compiler,
    engine: &nu_protocol::engine::EngineState,
    id: nu_protocol::ModuleId,
    cache: &mut HashMap<nu_protocol::ModuleId, NodeId>,
) -> NodeId {
    if let Some(node) = cache.get(&id) {
        return *node;
    }
    let runtime = engine.get_module(id);
    let anchor = compiler.push_node(AstNode::Name);
    compiler.spans.push(Span::new(0, 0));
    cache.insert(id, anchor);
    let mut module = ModuleInfo::new(runtime.name.clone(), anchor, None);
    module.runtime_id = Some(id);
    module.path = runtime.real_file().map(|p| p.to_path_buf());
    module.runtime_env_blocks = runtime.env_blocks.clone();
    let main_name = b"main".to_vec();
    for (name, decl) in runtime
        .decls
        .iter()
        .chain(runtime.main.iter().map(|id| (&main_name, id)))
    {
        let builtin = compiler.import_runtime_declaration(*decl, engine.get_decl(*decl));
        module
            .exports
            .runtime_commands
            .insert(name.clone(), builtin);
    }
    for (name, var) in &runtime.constants {
        let node = compiler.push_node(AstNode::Variable);
        compiler.spans.push(Span::new(0, 0));
        let local = crate::id::VarId::new(compiler.variables.len());
        compiler
            .variables
            .push(crate::resolver::Variable { is_mutable: false });
        compiler.var_resolution.insert(node, local);
        compiler.prebound_variables.insert(local, *var);
        if let Some(value) = engine.get_constant(*var) {
            compiler.constants.insert(local, value.clone());
        }
        module.exports.variables.insert(name.clone(), node);
    }
    for (name, ty) in &runtime.type_aliases {
        let source = format!(
            "type LocalImported = {}\n",
            crate::compiler::annotation_type_source(&engine.get_type_alias(*ty).shape.to_type())
        );
        if let Ok(root) =
            crate::source_loading::append_file(compiler, "<module-type>", source.as_bytes())
            && let Some(node) = compiler.get_block(root).nodes.first()
            && let AstNode::TypeAlias { ty, .. } = *compiler.get_node(*node)
        {
            module.exports.type_decls.insert(name.clone(), ty);
            let id = crate::id::TypeDeclId::new(compiler.type_decls.len());
            compiler
                .type_decls
                .push(crate::resolver::TypeDecl::Alias(ty));
            compiler.type_resolution.insert(ty, id);
        }
    }
    for (name, sub) in &runtime.submodules {
        let sub = import_one(compiler, engine, *sub, cache);
        module.exports.modules.insert(name.clone(), sub);
    }
    compiler.modules.insert(anchor, module);
    anchor
}
