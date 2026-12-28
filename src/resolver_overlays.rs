use super::*;
use crate::{
    overlays::{OverlayEffect, OverlayInfo, OverlaySession},
    parser::OverlayAction,
};

#[derive(Clone)]
pub(super) struct OverlayContext {
    pub session: OverlaySession,
    pub owns: bool,
}
fn merge(target: &mut Frame, source: &Frame) {
    for (name, node) in &source.decls {
        target.runtime_commands.remove(name);
        target.decls.insert(name.clone(), *node);
    }
    for (name, id) in &source.runtime_commands {
        target.decls.remove(name);
        target.runtime_commands.insert(name.clone(), *id);
    }
    target.variables.extend(source.variables.clone());
    target.type_decls.extend(source.type_decls.clone());
    target.modules.extend(source.modules.clone());
    target
        .hidden
        .commands
        .extend(source.hidden.commands.clone());
    target
        .hidden
        .variables
        .extend(source.hidden.variables.clone());
    target.hidden.types.extend(source.hidden.types.clone());
    target.hidden.modules.extend(source.hidden.modules.clone());
    for id in &source.hidden.used_runtime_commands {
        target.hidden.runtime_commands.remove(id);
        target.hidden.used_runtime_commands.insert(*id);
    }
    for id in &source.hidden.used_local_commands {
        target.hidden.local_commands.remove(id);
        target.hidden.used_local_commands.insert(*id);
    }
    for id in &source.hidden.runtime_commands {
        target.hidden.used_runtime_commands.remove(id);
        target.hidden.runtime_commands.insert(*id);
    }
    for id in &source.hidden.local_commands {
        target.hidden.used_local_commands.remove(id);
        target.hidden.local_commands.insert(*id);
    }
}
impl Resolver<'_> {
    pub(super) fn ensure_overlay_context(&mut self) {
        let Some(&scope) = self.scope_stack.last() else {
            return;
        };
        if self.overlay_contexts.contains_key(&scope) {
            return;
        }
        let parent = self
            .scope_stack
            .iter()
            .rev()
            .skip(1)
            .find(|id| self.overlay_contexts.contains_key(id))
            .copied();
        if let Some(parent) = parent {
            self.sync_overlay_scope(parent);
        }
        let node = self.scope[scope.get()].node_id;
        let mut session = parent
            .and_then(|id| self.overlay_contexts.get(&id).map(|c| c.session.clone()))
            .or_else(|| self.compiler.imported_overlays.clone())
            .unwrap_or_else(|| OverlaySession::empty(node));
        let owns = Some(node) == self.compiler.root;
        let current = self.scope[scope.get()].clone();
        if owns {
            let name = session
                .active
                .last()
                .cloned()
                .unwrap_or_else(|| b"zero".to_vec());
            if let Some(owner) = session.overlays.get_mut(&name) {
                merge(&mut owner.frame, &current);
            }
        } else {
            merge(&mut session.lexical, &current);
        }
        session.projected = current;
        self.overlay_contexts
            .insert(scope, OverlayContext { session, owns });
        self.project_overlay_scope(scope);
    }
    pub(super) fn sync_overlay_scope(&mut self, scope: ScopeId) {
        let Some(context) = self.overlay_contexts.get_mut(&scope) else {
            return;
        };
        let frame = &self.scope[scope.get()];
        let old = &context.session.projected;
        let mut delta = Frame::new(FrameType::Light, frame.node_id);
        macro_rules! changed {
            ($field:ident) => {
                for (name, id) in &frame.$field {
                    if old.$field.get(name) != Some(id) {
                        delta.$field.insert(name.clone(), *id);
                    }
                }
            };
        }
        changed!(variables);
        changed!(type_decls);
        changed!(decls);
        changed!(runtime_commands);
        changed!(modules);
        delta.hidden.runtime_commands = frame
            .hidden
            .runtime_commands
            .difference(&old.hidden.runtime_commands)
            .copied()
            .collect();
        delta.hidden.local_commands = frame
            .hidden
            .local_commands
            .difference(&old.hidden.local_commands)
            .copied()
            .collect();
        delta.hidden.used_runtime_commands = frame
            .hidden
            .used_runtime_commands
            .difference(&old.hidden.used_runtime_commands)
            .copied()
            .collect();
        delta.hidden.used_local_commands = frame
            .hidden
            .used_local_commands
            .difference(&old.hidden.used_local_commands)
            .copied()
            .collect();
        delta.hidden.types = frame
            .hidden
            .types
            .difference(&old.hidden.types)
            .cloned()
            .collect();
        if context.owns {
            let name = context
                .session
                .active
                .last()
                .expect("active overlay")
                .clone();
            merge(
                &mut context
                    .session
                    .overlays
                    .get_mut(&name)
                    .expect("overlay")
                    .frame,
                &delta,
            );
        } else {
            merge(&mut context.session.lexical, &delta);
        }
        context.session.projected = frame.clone();
    }
    pub(super) fn project_overlay_scope(&mut self, scope: ScopeId) {
        let context = &mut self
            .overlay_contexts
            .get_mut(&scope)
            .expect("overlay context");
        let original = &self.scope[scope.get()];
        let mut result = Frame::new(FrameType::Scope, original.node_id);
        result.parent = original.parent;
        for name in &context.session.active {
            if let Some(info) = context.session.overlays.get(name) {
                merge(&mut result, &info.frame);
            }
        }
        merge(&mut result, &context.session.lexical);
        let explicit_locals = result.hidden.local_commands.clone();
        let explicit_runtime = result.hidden.runtime_commands.clone();
        for (name, info) in &context.session.overlays {
            if !context.session.active.contains(name) {
                for (name, node) in &info.frame.variables {
                    let _ = node;
                    if !result.variables.contains_key(name) {
                        result.hidden.variables.insert(name.clone());
                    }
                }
                for name in info.frame.type_decls.keys() {
                    if !result.type_decls.contains_key(name) {
                        result.hidden.types.insert(name.clone());
                    }
                }
                for name in info.frame.modules.keys() {
                    if !result.modules.contains_key(name) {
                        result.hidden.modules.insert(name.clone());
                    }
                }
                for node in info.frame.decls.values() {
                    if let Some(id) = self.decl_resolution.get(node) {
                        result.hidden.local_commands.insert(*id);
                    }
                }
                for id in info.frame.runtime_commands.values() {
                    if let Some(id) = self.compiler.runtime_commands.get(id) {
                        result.hidden.runtime_commands.insert(*id);
                    }
                }
            }
        }
        let visible_locals: std::collections::HashSet<_> = result
            .decls
            .values()
            .filter_map(|n| self.decl_resolution.get(n))
            .copied()
            .collect();
        let visible_runtime: std::collections::HashSet<_> = result
            .runtime_commands
            .values()
            .filter_map(|b| self.compiler.runtime_commands.get(b))
            .copied()
            .collect();
        for id in visible_locals {
            if !explicit_locals.contains(&id) {
                result.hidden.local_commands.remove(&id);
                result.hidden.used_local_commands.insert(id);
            }
        }
        for id in visible_runtime {
            if !explicit_runtime.contains(&id) {
                result.hidden.runtime_commands.remove(&id);
                result.hidden.used_runtime_commands.insert(id);
            }
        }
        if let Some(seed) = self.compiler.scope.first() {
            for name in seed.variables.keys() {
                if !result.variables.contains_key(name) {
                    result.hidden.variables.insert(name.clone());
                }
            }
        }
        for name in self.compiler.imported_type_aliases.keys() {
            if !result.type_decls.contains_key(name) {
                result.hidden.types.insert(name.clone());
            }
        }
        for name in self.compiler.imported_modules.keys() {
            if !result.modules.contains_key(name) {
                result.hidden.modules.insert(name.clone());
            }
        }
        context.session.projected = result.clone();
        self.scope[scope.get()] = result;
    }
    pub(super) fn finish_overlay_scope(&mut self, scope: ScopeId) {
        self.sync_overlay_scope(scope);
        if let Some(context) = self.overlay_contexts.get(&scope) {
            self.overlay_sessions
                .insert(self.scope[scope.get()].node_id, context.session.clone());
        }
    }
    pub(super) fn claim_overlay_declaration(&mut self, node: NodeId) {
        let name_node = match *self.compiler.get_node(node) {
            AstNode::Def { name, .. } | AstNode::Extern { name, .. } => name,
            AstNode::Alias { new_name, .. } => new_name,
            _ => return,
        };
        let Some(&scope) = self.scope_stack.last() else {
            return;
        };
        if !self.overlay_contexts.contains_key(&scope) {
            return;
        }
        self.sync_overlay_scope(scope);
        let name = crate::modules::text(self.compiler, name_node);
        let context = self.overlay_contexts.get_mut(&scope).expect("context");
        context
            .session
            .lexical
            .decls
            .retain(|_, id| *id != name_node);
        for info in context.session.overlays.values_mut() {
            info.frame.decls.retain(|_, id| *id != name_node);
        }
        let target = if context.owns {
            let active = context.session.active.last().expect("active");
            &mut context
                .session
                .overlays
                .get_mut(active)
                .expect("overlay")
                .frame
        } else {
            &mut context.session.lexical
        };
        target.runtime_commands.remove(&name);
        target.decls.insert(name.clone(), name_node);
        self.scope[scope.get()].runtime_commands.remove(&name);
        self.scope[scope.get()].decls.insert(name, name_node);
        context.session.projected = self.scope[scope.get()].clone();
    }
    fn overlay_constant(&mut self, node: NodeId) -> Option<nu_protocol::Value> {
        if !matches!(
            self.compiler.get_node(node),
            AstNode::Name | AstNode::String | AstNode::RawString
        ) {
            self.resolve_node(node);
        }
        match crate::const_eval::evaluate(
            self.compiler,
            node,
            &self.var_resolution,
            &self.constants,
            &self.call_resolution,
        ) {
            Ok(v) => Some(v),
            Err(e) => {
                self.errors.push(e);
                None
            }
        }
    }
    fn overlay_name(&mut self, node: NodeId) -> Option<Vec<u8>> {
        let value = self.overlay_constant(node)?;
        match value.as_str() {
            Ok(s) => Some(s.as_bytes().to_vec()),
            Err(e) => {
                self.error(&e.to_string(), node);
                None
            }
        }
    }
    fn overlay_import_frame(
        &mut self,
        module: NodeId,
        name: &[u8],
        prefix: bool,
        site: NodeId,
    ) -> Frame {
        let scope = *self.scope_stack.last().expect("scope");
        let saved = self.scope[scope.get()].clone();
        self.scope[scope.get()] = Frame::new(FrameType::Overlay, site);
        let Some(mut info) = self.modules.get(&module).cloned() else {
            return saved;
        };
        let original = info.name.clone();
        info.name = name.to_vec();
        self.modules.insert(module, info.clone());
        let mut effect = crate::modules::ImportEffect::default();
        if prefix {
            self.import_members(module, &[], site, &mut effect);
        } else {
            for (name, id) in &info.exports.decls {
                self.scope[scope.get()].decls.insert(
                    if name == b"main" {
                        info.name.clone()
                    } else {
                        name.clone()
                    },
                    *id,
                );
            }
            for (name, id) in &info.exports.runtime_commands {
                self.scope[scope.get()].runtime_commands.insert(
                    if name == b"main" {
                        info.name.clone()
                    } else {
                        name.clone()
                    },
                    *id,
                );
            }
            self.scope[scope.get()]
                .variables
                .extend(info.exports.variables.clone());
            self.scope[scope.get()]
                .type_decls
                .extend(info.exports.type_decls.clone());
            for &sub in info.exports.modules.values() {
                self.import_members(sub, &[], site, &mut effect);
            }
        }
        self.modules.get_mut(&module).expect("module").name = original;
        let mut frame = self.scope[scope.get()].clone();
        if prefix {
            let key = crate::modules::variable_namespace(name);
            if let Some(anchor) = frame.variables.get(&key).copied()
                && anchor != site
                && let Some(old) = self.var_resolution.get(&anchor).copied()
                && let Some(value) = self.constants.get(&old).cloned()
            {
                let local = VarId::new(self.variables.len());
                self.variables.push(Variable { is_mutable: false });
                self.var_resolution.insert(site, local);
                self.constants.insert(local, value);
                frame.variables.insert(key, site);
            }
        }
        self.scope[scope.get()] = saved;
        frame
    }
    pub(super) fn resolve_overlay(&mut self, node: NodeId, action: OverlayAction) {
        if action == OverlayAction::Group {
            return;
        }
        self.record_source_directories(node);
        self.ensure_overlay_context();
        let scope = *self.scope_stack.last().expect("scope");
        self.sync_overlay_scope(scope);
        match action {
            OverlayAction::New { name, reload } => {
                let Some(name) = self.overlay_name(name) else {
                    return;
                };
                let frame = Frame::new(FrameType::Overlay, node);
                self.modules.insert(
                    node,
                    crate::modules::ModuleInfo::new(name.clone(), node, None),
                );
                let context = self.overlay_contexts.get_mut(&scope).expect("context");
                context
                    .session
                    .overlays
                    .entry(name.clone())
                    .or_insert_with(|| OverlayInfo {
                        name: name.clone(),
                        origin: Some(node),
                        prefixed: false,
                        frame: frame.clone(),
                        original: frame,
                    });
                context.session.active.retain(|n| n != &name);
                context.session.active.push(name.clone());
                context.owns = true;
                self.overlay_effects
                    .insert(node, OverlayEffect::New { name, reload });
            }
            OverlayAction::Use {
                name: operand,
                rename,
                prefix,
                reload,
            } => {
                let Some(value) = self.overlay_constant(operand) else {
                    return;
                };
                if value.is_nothing() {
                    self.overlay_effects.insert(node, OverlayEffect::Noop);
                    return;
                }
                let name = match value.as_str() {
                    Ok(name) => name.as_bytes().to_vec(),
                    Err(e) => {
                        self.error(&e.to_string(), operand);
                        return;
                    }
                };
                let rename = if let Some(rename) = rename {
                    let Some(value) = self.overlay_name(rename) else {
                        return;
                    };
                    Some(value)
                } else {
                    None
                };
                let existing = self.overlay_contexts[&scope]
                    .session
                    .overlays
                    .get(&name)
                    .cloned();
                if let Some(existing) = &existing {
                    if existing.prefixed != prefix {
                        self.error("Overlay prefix mismatch; reactivate it with the original --prefix setting",operand);
                        return;
                    }
                    if rename.as_ref().is_some_and(|n| n != &name) {
                        self.error("An existing overlay cannot be renamed", operand);
                        return;
                    }
                }
                let mut origin = self
                    .find_module(&name)
                    .or_else(|| existing.as_ref().and_then(|o| o.origin));
                if let Some(source) = self.compiler.prepared_sources.get(&node) {
                    let module_name = source
                        .path
                        .as_ref()
                        .map(|p| crate::modules::file_module_name(p))
                        .unwrap_or_else(|| name.clone());
                    self.build_module(node, module_name.clone(), source.root);
                    self.scope[scope.get()].modules.insert(module_name, node);
                    self.sync_overlay_scope(scope);
                    origin = Some(node);
                }
                let Some(origin) = origin else {
                    self.error("Overlay module is not available; file overlays require strict source preparation",operand);
                    return;
                };
                let final_name = rename.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|o| o.name.clone())
                        .unwrap_or_else(|| self.modules[&origin].name.clone())
                });
                let updated = existing.as_ref().is_none_or(|o| o.origin != Some(origin)) || reload;
                if updated {
                    let mut frame = self.overlay_import_frame(origin, &final_name, prefix, node);
                    let original = frame.clone();
                    if let Some(old) = &existing {
                        let mut custom = old.frame.clone();
                        custom.decls.retain(|n, _| {
                            !old.original.decls.contains_key(n)
                                && !old.original.runtime_commands.contains_key(n)
                        });
                        custom.runtime_commands.retain(|n, _| {
                            !old.original.decls.contains_key(n)
                                && !old.original.runtime_commands.contains_key(n)
                        });
                        custom
                            .variables
                            .retain(|n, _| !old.original.variables.contains_key(n));
                        custom
                            .type_decls
                            .retain(|n, _| !old.original.type_decls.contains_key(n));
                        custom
                            .modules
                            .retain(|n, _| !old.original.modules.contains_key(n));
                        merge(&mut frame, &custom);
                    }
                    self.overlay_contexts
                        .get_mut(&scope)
                        .expect("context")
                        .session
                        .overlays
                        .insert(
                            final_name.clone(),
                            OverlayInfo {
                                name: final_name.clone(),
                                origin: Some(origin),
                                prefixed: prefix,
                                frame,
                                original,
                            },
                        );
                    self.import_effects.insert(
                        node,
                        crate::modules::ImportEffect {
                            modules: vec![origin],
                            introduced: Default::default(),
                        },
                    );
                }
                let context = self.overlay_contexts.get_mut(&scope).expect("context");
                context.session.active.retain(|n| n != &final_name);
                context.session.active.push(final_name.clone());
                context.owns = true;
                self.overlay_effects.insert(
                    node,
                    OverlayEffect::Use {
                        name: final_name,
                        activate_env: updated,
                        module: origin,
                    },
                );
            }
            OverlayAction::Hide {
                name,
                keep_custom,
                keep_env,
            } => {
                if let Some(value) = keep_env {
                    self.resolve_node(value);
                }
                let name = if let Some(name) = name {
                    let Some(name) = self.overlay_name(name) else {
                        return;
                    };
                    name
                } else {
                    self.overlay_contexts[&scope]
                        .session
                        .active
                        .last()
                        .expect("active")
                        .clone()
                };
                if name == b"zero" {
                    self.error("Cannot hide the default overlay", node);
                    return;
                }
                let context = self.overlay_contexts.get_mut(&scope).expect("context");
                if !context.session.active.contains(&name) {
                    self.error("Overlay is not active", node);
                    return;
                }
                context.session.active.retain(|n| n != &name);
                if keep_custom {
                    let old = context.session.overlays[&name].clone();
                    let active = context.session.active.last().expect("active").clone();
                    let target = &mut context
                        .session
                        .overlays
                        .get_mut(&active)
                        .expect("overlay")
                        .frame;
                    for (n, id) in old.frame.decls {
                        if !old.original.decls.contains_key(&n)
                            && !old.original.runtime_commands.contains_key(&n)
                        {
                            target.decls.insert(n, id);
                        }
                    }
                    for (n, id) in old.frame.runtime_commands {
                        if !old.original.decls.contains_key(&n)
                            && !old.original.runtime_commands.contains_key(&n)
                        {
                            target.runtime_commands.insert(n, id);
                        }
                    }
                    for (n, id) in old.frame.type_decls {
                        if !old.original.type_decls.contains_key(&n) {
                            target.type_decls.insert(n, id);
                        }
                    }
                }
                context.owns = Some(self.scope[scope.get()].node_id) == self.compiler.root;
                self.overlay_effects
                    .insert(node, OverlayEffect::Hide { name, keep_env });
            }
            OverlayAction::Group => {}
        }
        self.project_overlay_scope(scope);
    }
}
