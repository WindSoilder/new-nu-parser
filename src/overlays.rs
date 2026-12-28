//! Owned frontend overlay scopes. These contain only local IDs and metadata.
use crate::{
    compiler::{Compiler, Span},
    id::{NodeId, TypeDeclId, VarId},
    parser::AstNode,
    resolver::{Frame, FrameType, TypeDecl, Variable},
};
use std::collections::HashMap;
pub const ORIGIN_KEY: &[u8] = b"\0local-overlay-origin-v1";
pub fn metadata_frame<'a>(
    engine: &'a nu_protocol::engine::EngineState,
    overlay: &nu_protocol::engine::OverlayFrame,
) -> Option<&'a nu_protocol::Module> {
    let id = *overlay.modules.get(ORIGIN_KEY)?;
    if id.get() >= engine.num_modules() {
        return None;
    }
    let marker = engine.get_module(id);
    (marker.name == ORIGIN_KEY
        && marker.main.is_none()
        && marker.env_blocks.is_empty()
        && marker.imported_modules.len() == 1
        && marker.imported_modules[0].get() < engine.num_modules()
        && marker
            .decls
            .values()
            .all(|id| id.get() < engine.num_decls())
        && marker
            .constants
            .values()
            .all(|id| id.get() < engine.num_vars())
        && marker
            .type_aliases
            .values()
            .all(|id| id.get() < engine.num_type_aliases())
        && marker
            .submodules
            .values()
            .all(|id| id.get() < engine.num_modules()))
    .then_some(marker)
}
pub fn metadata_origin(
    engine: &nu_protocol::engine::EngineState,
    overlay: &nu_protocol::engine::OverlayFrame,
) -> nu_protocol::ModuleId {
    metadata_frame(engine, overlay)
        .map(|m| m.imported_modules[0])
        .unwrap_or(overlay.origin)
}
pub fn visible_variable(
    engine: &nu_protocol::engine::EngineState,
    name: &[u8],
) -> Option<nu_protocol::VarId> {
    let name = if name.starts_with(b"$") {
        name.to_vec()
    } else {
        [b"$".as_slice(), name].concat()
    };
    for id in engine.scope.active_overlays.iter().rev() {
        let overlay = &engine.scope.overlays[id.get()].1;
        let id = if let Some(frame) = metadata_frame(engine, overlay) {
            frame.constants.get(&name)
        } else {
            overlay.vars.get(&name)
        };
        if let Some(id) = id {
            return Some(*id);
        }
    }
    None
}
fn original_frame(
    engine: &nu_protocol::engine::EngineState,
    id: nu_protocol::ModuleId,
    name: &[u8],
    prefix: bool,
    frame: &Frame,
) -> Frame {
    let module = engine.get_module(id);
    let mut original = Frame::new(FrameType::Overlay, frame.node_id);
    for command in module.decls.keys().chain(
        module
            .main
            .iter()
            .map(|_| b"main".as_slice().to_vec())
            .collect::<Vec<_>>()
            .iter(),
    ) {
        let command = if command == b"main" {
            name.to_vec()
        } else if prefix {
            [name, b" ", command].concat()
        } else {
            command.clone()
        };
        if let Some(id) = frame.runtime_commands.get(&command) {
            original.runtime_commands.insert(command, *id);
        }
    }
    if prefix {
        let normalized = crate::modules::variable_namespace(name);
        if let Some(id) = frame.variables.get(&normalized) {
            original.variables.insert(normalized, *id);
        }
        if let Some(id) = frame.modules.get(name) {
            original.modules.insert(name.to_vec(), *id);
        }
    } else {
        for name in module.constants.keys() {
            if let Some(id) = frame.variables.get(name) {
                original.variables.insert(name.clone(), *id);
            }
        }
        for name in module.type_aliases.keys() {
            if let Some(id) = frame.type_decls.get(name) {
                original.type_decls.insert(name.clone(), *id);
            }
        }
        for (name, sub) in &module.submodules {
            let nested = original_frame(engine, *sub, name, true, frame);
            original.runtime_commands.extend(nested.runtime_commands);
            original.variables.extend(nested.variables);
            original.modules.extend(nested.modules);
        }
    }
    original
}

#[derive(Clone, Debug)]
pub struct OverlayInfo {
    pub name: Vec<u8>,
    pub origin: Option<NodeId>,
    pub prefixed: bool,
    pub frame: Frame,
    pub original: Frame,
}
#[derive(Clone, Debug)]
pub struct OverlaySession {
    pub overlays: HashMap<Vec<u8>, OverlayInfo>,
    pub active: Vec<Vec<u8>>,
    pub lexical: Frame,
    pub projected: Frame,
}
impl OverlaySession {
    pub fn empty(node: NodeId) -> Self {
        let frame = Frame::new(FrameType::Scope, node);
        let info = OverlayInfo {
            name: b"zero".to_vec(),
            origin: None,
            prefixed: false,
            frame: frame.clone(),
            original: frame.clone(),
        };
        Self {
            overlays: HashMap::from([(b"zero".to_vec(), info)]),
            active: vec![b"zero".to_vec()],
            lexical: frame.clone(),
            projected: frame,
        }
    }
}
#[derive(Clone, Debug)]
pub enum OverlayEffect {
    Noop,
    New {
        name: Vec<u8>,
        reload: bool,
    },
    Use {
        name: Vec<u8>,
        activate_env: bool,
        module: NodeId,
    },
    Hide {
        name: Vec<u8>,
        keep_env: Option<NodeId>,
    },
}
fn anchor(compiler: &mut Compiler, ast: AstNode) -> NodeId {
    let node = compiler.push_node(ast);
    compiler.spans.push(Span::new(0, 0));
    node
}
/// Import hidden overlays as metadata, without putting their names into visible scopes.
pub fn import_runtime(compiler: &mut Compiler, engine: &nu_protocol::engine::EngineState) {
    let mut cache = HashMap::new();
    // No synthetic syntax is needed for the empty default overlay. This also
    // keeps ordinary source arenas independent of imported command metadata.
    let node = NodeId::ZERO;
    let mut session = OverlaySession::empty(node);
    session.overlays.clear();
    session.active.clear();
    for (name, runtime) in &engine.scope.overlays {
        let mut frame = Frame::new(FrameType::Overlay, node);
        let metadata = metadata_frame(engine, runtime);
        let declarations: Vec<_> = metadata
            .map(|m| m.decls.iter().collect())
            .unwrap_or_else(|| runtime.decls.iter().collect());
        for (name, id) in declarations {
            let builtin = compiler.import_runtime_declaration(*id, engine.get_decl(*id));
            frame.runtime_commands.insert(name.clone(), builtin);
            if !runtime.visibility.is_decl_id_visible(id) {
                frame.hidden.runtime_commands.insert(*id);
            }
        }
        let variables: Vec<_> = metadata
            .map(|m| m.constants.iter().collect())
            .unwrap_or_else(|| runtime.vars.iter().collect());
        for (name, id) in variables {
            let variable = engine.get_var(*id);
            let binding = anchor(compiler, AstNode::Variable);
            let local = VarId::new(compiler.variables.len());
            compiler.variables.push(Variable {
                is_mutable: variable.mutable,
            });
            compiler.var_resolution.insert(binding, local);
            compiler.prebound_variables.insert(local, *id);
            if let Some(value) = engine.get_constant(*id) {
                compiler.constants.insert(local, value.clone());
            }
            frame
                .variables
                .insert(name.strip_prefix(b"$").unwrap_or(name).to_vec(), binding);
        }
        let modules: Vec<_> = metadata
            .map(|m| m.submodules.iter().collect())
            .unwrap_or_else(|| runtime.modules.iter().collect());
        for (name, id) in modules {
            if name.as_slice() == ORIGIN_KEY {
                continue;
            }
            let module = crate::modules::import_one(compiler, engine, *id, &mut cache);
            frame.modules.insert(name.clone(), module);
        }
        let types: Vec<_> = metadata
            .map(|m| m.type_aliases.iter().collect())
            .unwrap_or_else(|| runtime.type_aliases.iter().collect());
        for (name, id) in types {
            if !runtime.visibility.is_type_alias_id_visible(id) {
                continue;
            }
            let source = format!(
                "type OverlayImported = {}\n",
                crate::compiler::annotation_type_source(
                    &engine.get_type_alias(*id).shape.to_type()
                )
            );
            if let Ok(root) =
                crate::source_loading::append_file(compiler, "<overlay-type>", source.as_bytes())
                && let Some(&node) = compiler.get_block(root).nodes.first()
                && let AstNode::TypeAlias { ty, .. } = *compiler.get_node(node)
            {
                let local = TypeDeclId::new(compiler.type_decls.len());
                compiler.type_decls.push(TypeDecl::Alias(ty));
                compiler.type_resolution.insert(ty, local);
                frame.type_decls.insert(name.clone(), ty);
                compiler.runtime_type_aliases.insert(ty, *id);
            }
        }
        let runtime_origin = metadata_origin(engine, runtime);
        let origin = (runtime_origin.get() != 0)
            .then(|| crate::modules::import_one(compiler, engine, runtime_origin, &mut cache));
        let info = OverlayInfo {
            name: name.clone(),
            origin,
            prefixed: runtime.prefixed,
            frame: frame.clone(),
            original: original_frame(engine, runtime_origin, name, runtime.prefixed, &frame),
        };
        session.overlays.insert(name.clone(), info);
    }
    session.active = engine
        .scope
        .active_overlays
        .iter()
        .map(|id| engine.scope.overlays[id.get()].0.clone())
        .collect();
    compiler.imported_overlays = Some(session);
}
