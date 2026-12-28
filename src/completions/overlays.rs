//! Side-effect-free overlay hints from committed metadata and inline syntax.
use super::{
    CompletionSession, SessionVariable,
    modules::ModuleHint,
    scope::{VisibleSymbols, VisibleVariable},
};
use crate::{
    compiler::Compiler,
    id::NodeId,
    parser::{AstNode, OverlayAction},
};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Default)]
pub(crate) struct OverlayHints {
    frames: BTreeMap<String, ModuleHint>,
    originals: BTreeMap<String, ModuleHint>,
    active: Vec<String>,
    lexical: BTreeMap<String, SessionVariable>,
}
impl OverlayHints {
    pub fn new(session: &CompletionSession) -> Self {
        let mut result = Self::default();
        if let Some((engine, stack)) = &session.runtime {
            for (name, overlay) in &engine.scope.overlays {
                let name = String::from_utf8_lossy(name).into_owned();
                let mut hint = ModuleHint {
                    name: name.clone(),
                    ..Default::default()
                };
                let metadata = crate::overlays::metadata_frame(engine, overlay);
                let declarations: Vec<_> = metadata
                    .map(|m| m.decls.iter().collect())
                    .unwrap_or_else(|| overlay.decls.iter().collect());
                for (name, id) in declarations {
                    if overlay.visibility.is_decl_id_visible(id) {
                        let name = String::from_utf8_lossy(name).into_owned();
                        let mut sig = engine.get_decl(*id).signature();
                        sig.name = name.clone();
                        hint.runtime_commands.insert(name, sig);
                    }
                }
                let variables: Vec<_> = metadata
                    .map(|m| m.constants.iter().collect())
                    .unwrap_or_else(|| overlay.vars.iter().collect());
                for (name, id) in variables {
                    let metadata = SessionVariable {
                        ty: engine.get_var(*id).ty.clone(),
                        value: engine
                            .get_constant(*id)
                            .cloned()
                            .or_else(|| stack.get_var(*id, nu_protocol::Span::unknown()).ok()),
                    };
                    hint.variables.insert(
                        String::from_utf8_lossy(name).trim_start_matches('$').into(),
                        metadata,
                    );
                }
                let origin = crate::overlays::metadata_origin(engine, overlay);
                let module = super::modules::from_runtime(engine, origin, name.clone(), 0);
                result.originals.insert(
                    name.clone(),
                    overlay_exports(&module, &name, overlay.prefixed),
                );
                result.frames.insert(name, hint);
            }
            result.active = engine
                .scope
                .active_overlays
                .iter()
                .map(|id| String::from_utf8_lossy(&engine.scope.overlays[id.get()].0).into_owned())
                .collect();
        }
        if result.active.is_empty() {
            result.active.push("zero".into());
            result.frames.insert("zero".into(), ModuleHint::default());
        }
        result
    }
    fn render(&self, visible: &mut VisibleSymbols, session: &CompletionSession) {
        let mut combined = ModuleHint::default();
        for name in &self.active {
            if let Some(frame) = self.frames.get(name) {
                for (name, node) in &frame.commands {
                    combined.runtime_commands.remove(name);
                    combined.commands.insert(name.clone(), *node);
                }
                for (name, sig) in &frame.runtime_commands {
                    combined.commands.remove(name);
                    combined.runtime_commands.insert(name.clone(), sig.clone());
                }
                combined.variables.extend(frame.variables.clone());
            }
        }
        combined.variables.extend(self.lexical.clone());
        let all: BTreeSet<_> = session
            .commands
            .keys()
            .chain(visible.commands.keys())
            .chain(visible.runtime_commands.keys())
            .cloned()
            .collect();
        visible
            .hidden_commands
            .extend(all.into_iter().filter(|name| {
                !combined.commands.contains_key(name)
                    && !combined.runtime_commands.contains_key(name)
            }));
        for name in combined
            .commands
            .keys()
            .chain(combined.runtime_commands.keys())
        {
            visible.hidden_commands.remove(name);
        }
        visible.commands = combined.commands;
        visible.runtime_commands = combined.runtime_commands;
        visible.variables = combined
            .variables
            .into_iter()
            .map(|(name, metadata)| (name, VisibleVariable { metadata }))
            .collect();
        visible.overlays = self.frames.keys().cloned().collect();
        visible.active_overlays = self.active.iter().cloned().collect();
    }
    pub fn preserve_lexical(&mut self, visible: &VisibleSymbols) {
        for (name, var) in &visible.variables {
            if !self.frames.values().any(|f| f.variables.contains_key(name)) {
                self.lexical.insert(name.clone(), var.metadata.clone());
            }
        }
    }
    pub fn record(&mut self, compiler: &Compiler, node: NodeId, visible: &VisibleSymbols) {
        let Some(active) = self.active.last() else {
            return;
        };
        let frame = self.frames.entry(active.clone()).or_default();
        match *compiler.get_node(node) {
            AstNode::Def { name, .. }
            | AstNode::Extern { name, .. }
            | AstNode::Alias { new_name: name, .. } => {
                if let Some(name) = super::scope::name_text(compiler, name) {
                    frame.runtime_commands.remove(&name);
                    frame.commands.insert(name, node);
                }
            }
            AstNode::Let { variable_name, .. } | AstNode::Const { variable_name, .. } => {
                if let Some(name) = super::scope::name_text(compiler, variable_name) {
                    let name = name.trim_start_matches('$');
                    if let Some(var) = visible.variables.get(name) {
                        frame.variables.insert(name.into(), var.metadata.clone());
                    }
                }
            }
            _ => {}
        }
    }
    pub fn apply(
        &mut self,
        compiler: &Compiler,
        node: NodeId,
        modules: &BTreeMap<String, ModuleHint>,
        visible: &mut VisibleSymbols,
        session: &CompletionSession,
    ) {
        let AstNode::Overlay(action) = *compiler.get_node(node) else {
            return;
        };
        let text = |node| super::scope::name_text(compiler, node);
        match action {
            OverlayAction::New { name, .. } => {
                let Some(name) = text(name) else {
                    return;
                };
                self.frames.entry(name.clone()).or_default();
                self.active.retain(|n| n != &name);
                self.active.push(name);
            }
            OverlayAction::Use {
                name,
                rename,
                prefix,
                ..
            } => {
                let Some(head) = text(name) else {
                    return;
                };
                let name = rename.and_then(text).unwrap_or_else(|| head.clone());
                if !self.frames.contains_key(&name) {
                    let Some(module) = modules.get(&head) else {
                        return;
                    };
                    let exports = overlay_exports(module, &name, prefix);
                    self.originals.insert(name.clone(), exports.clone());
                    self.frames.insert(name.clone(), exports);
                }
                self.active.retain(|n| n != &name);
                self.active.push(name);
            }
            OverlayAction::Hide {
                name, keep_custom, ..
            } => {
                let name = name.and_then(text).or_else(|| self.active.last().cloned());
                let Some(name) = name else {
                    return;
                };
                self.active.retain(|n| n != &name);
                if keep_custom {
                    if let Some(custom) = self.frames.get(&name).cloned()
                        && let Some(active) = self.active.last()
                    {
                        let original = self.originals.get(&name).cloned().unwrap_or_default();
                        let target = self.frames.entry(active.clone()).or_default();
                        for (name, node) in custom.commands {
                            if !original.commands.contains_key(&name)
                                && !original.runtime_commands.contains_key(&name)
                            {
                                target.runtime_commands.remove(&name);
                                target.commands.insert(name, node);
                            }
                        }
                        for (name, sig) in custom.runtime_commands {
                            if !original.commands.contains_key(&name)
                                && !original.runtime_commands.contains_key(&name)
                            {
                                target.commands.remove(&name);
                                target.runtime_commands.insert(name, sig);
                            }
                        }
                    }
                }
            }
            OverlayAction::Group => return,
        }
        self.render(visible, session);
    }
}
fn overlay_exports(module: &ModuleHint, name: &str, prefix: bool) -> ModuleHint {
    let mut result = ModuleHint {
        name: name.into(),
        ..Default::default()
    };
    for (command, node) in &module.commands {
        let key = if command == "main" {
            name.into()
        } else if prefix {
            format!("{name} {command}")
        } else {
            command.clone()
        };
        result.commands.insert(key, *node);
    }
    for (command, sig) in &module.runtime_commands {
        let key = if command == "main" {
            name.into()
        } else if prefix {
            format!("{name} {command}")
        } else {
            command.clone()
        };
        let mut sig = sig.clone();
        sig.name = key.clone();
        result.runtime_commands.insert(key, sig);
    }
    if prefix {
        if !module.variables.is_empty() {
            let value = module
                .variables
                .iter()
                .map(|(name, var)| Some((name.clone(), var.value.clone()?)))
                .collect::<Option<nu_protocol::Record>>()
                .map(|r| nu_protocol::Value::record(r, nu_protocol::Span::unknown()));
            result.variables.insert(
                String::from_utf8_lossy(&crate::modules::variable_namespace(name.as_bytes()))
                    .into_owned(),
                SessionVariable {
                    ty: value
                        .as_ref()
                        .map_or(nu_protocol::Type::Any, nu_protocol::Value::get_type),
                    value,
                },
            );
        }
    } else {
        result.variables = module.variables.clone();
        for (name, sub) in &module.modules {
            let nested = overlay_exports(sub, name, true);
            result.commands.extend(nested.commands);
            result.runtime_commands.extend(nested.runtime_commands);
            result.variables.extend(nested.variables);
        }
    }
    result
}
pub(crate) fn candidates(
    analysis: &super::CompletionAnalysis,
    visible: &VisibleSymbols,
) -> Option<Vec<super::CompletionCandidate>> {
    if matches!(
        analysis.site.kind,
        super::SiteKind::Variable | super::SiteKind::Member
    ) {
        return None;
    }
    let node = analysis
        .site
        .contexts
        .iter()
        .rev()
        .find(|node| matches!(analysis.compiler.get_node(**node), AstNode::Overlay(_)))?;
    let names: BTreeSet<_> = match analysis.compiler.get_node(*node) {
        AstNode::Overlay(OverlayAction::Use { .. }) => visible
            .overlays
            .iter()
            .chain(visible.modules.keys())
            .cloned()
            .collect(),
        AstNode::Overlay(OverlayAction::Hide { .. }) => visible.active_overlays.clone(),
        _ => return None,
    };
    Some(
        names
            .into_iter()
            .filter(|name| name.starts_with(&analysis.site.prefix))
            .map(|name| super::CompletionCandidate {
                replacement: name,
                range: analysis.site.replacement.clone(),
                kind: super::CompletionKind::Value,
                description: Some("Overlay".into()),
                append_whitespace: true,
            })
            .collect(),
    )
}
