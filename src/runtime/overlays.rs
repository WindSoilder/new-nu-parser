//! Runtime environment actions and persistent metadata for local overlay syntax.
use super::RuntimeBindings;
use crate::{
    compiler::Compiler,
    errors::SourceError,
    overlays::{OverlayEffect, OverlaySession},
    resolver::Frame,
};
use nu_protocol::{
    DeclId, PipelineData, PipelineExecutionData, ShellError, Signature,
    engine::{Call, Command, EngineState, OverlayFrame, ScopeFrame, Stack, StateWorkingSet},
};
use std::sync::Arc;
#[derive(Clone)]
struct OverlayCommand {
    name: String,
    effect: OverlayEffect,
    environment: Option<DeclId>,
}
fn keep_cwd(engine: &EngineState, stack: &mut Stack, change: impl FnOnce(&mut Stack)) {
    let saved: Vec<_> = ["PWD", "OLDPWD"]
        .into_iter()
        .filter_map(|name| {
            stack
                .get_env_var(engine, name)
                .map(|value| (name.to_owned(), value.clone()))
        })
        .collect();
    change(stack);
    for (name, value) in saved {
        stack.add_env_var(name, value);
    }
}
impl Command for OverlayCommand {
    fn name(&self) -> &str {
        &self.name
    }
    fn signature(&self) -> Signature {
        Signature::build(&self.name).optional(
            "keep_env",
            nu_protocol::SyntaxShape::Any,
            "Environment names to retain",
        )
    }
    fn description(&self) -> &str {
        "Execute a locally resolved overlay action"
    }
    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run_with_exit_status(engine, stack, call, input)
            .map(|r| r.body)
    }
    fn run_with_exit_status(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineExecutionData, ShellError> {
        use nu_engine::CallExt;
        match &self.effect {
            OverlayEffect::Noop => {}
            OverlayEffect::New { name, reload } => {
                let name = String::from_utf8_lossy(name).into_owned();
                if *reload {
                    let before = stack.clone();
                    stack.add_overlay(name);
                    nu_engine::redirect_env(engine, stack, &before);
                } else {
                    keep_cwd(engine, stack, |stack| stack.add_overlay(name));
                }
            }
            OverlayEffect::Use {
                name, activate_env, ..
            } => {
                let mut environment = None;
                if *activate_env && let Some(id) = self.environment {
                    let mut child = Stack::with_parent(Arc::new(stack.clone()));
                    let nested = Call::build(id, call.head).finish();
                    let result = engine
                        .get_decl(id)
                        .run_with_exit_status(engine, &mut child, &nested, input);
                    nested.leave(&mut child);
                    let result = result?;
                    result.body.drain()?;
                    nu_protocol::process::check_exit_status_future(result.exit)?;
                    environment = Some(child);
                }
                let name = String::from_utf8_lossy(name).into_owned();
                keep_cwd(engine, stack, |stack| stack.add_overlay(name));
                if let Some(child) = environment {
                    let mut guard = nu_engine::FileVarsGuard::new(engine, stack);
                    nu_engine::redirect_env(engine, &mut guard, &child);
                }
                stack.update_config(engine)?;
            }
            OverlayEffect::Hide { name, keep_env } => {
                let name = String::from_utf8_lossy(name).into_owned();
                if !stack.is_overlay_active(&name) {
                    return Err(ShellError::OverlayNotFoundAtRuntime {
                        overlay_name: name,
                        span: call.head,
                    });
                }
                let mut retained = vec![];
                if keep_env.is_some() {
                    let names: Vec<String> = call.req(engine, stack, 0)?;
                    for name in names {
                        let value = stack.get_env_var(engine, &name).cloned().ok_or_else(|| {
                            ShellError::EnvVarNotFoundAtRuntime {
                                envvar_name: name.clone(),
                                span: call.head,
                                help: None,
                            }
                        })?;
                        retained.push((name, value));
                    }
                }
                let hidden = stack.get_hidden_env_vars(&name, engine);
                keep_cwd(engine, stack, |stack| {
                    stack.remove_overlay(&name);
                    for (name, value) in hidden {
                        stack.add_env_var(name, value);
                    }
                    for (name, value) in retained {
                        stack.add_env_var(name, value);
                    }
                });
                stack.update_config(engine)?;
            }
        }
        Ok(PipelineExecutionData::empty())
    }
}
pub(super) fn allocate(
    compiler: &Compiler,
    bindings: &mut RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
) {
    if let Some(builtin) = compiler.find_builtin(b"scope modules")
        && let Some(target) = bindings.builtins.get(&builtin).copied()
    {
        let signature = working_set.get_decl(target).signature();
        working_set.enter_scope();
        let id = working_set.add_decl(Box::new(ScopeModules { target, signature }));
        working_set.exit_scope();
        for (local, runtime) in &compiler.runtime_commands {
            if *runtime == target {
                bindings.builtins.insert(*local, id);
            }
        }
    }
    for (&node, effect) in &compiler.overlay_effects {
        let environment = bindings.import_commands.get(&node).copied();
        working_set.enter_scope();
        let id = working_set.add_decl(Box::new(OverlayCommand {
            name: format!("<local-overlay-{}>", node.get()),
            effect: effect.clone(),
            environment,
        }));
        working_set.exit_scope();
        bindings.import_commands.insert(node, id);
    }
}
fn convert(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    working_set: &StateWorkingSet<'_>,
    frame: &Frame,
    origin: nu_protocol::ModuleId,
    prefixed: bool,
) -> OverlayFrame {
    let mut result = OverlayFrame::from_origin(origin, prefixed);
    for (name, node) in &frame.decls {
        if let Some(id) = compiler
            .decl_resolution
            .get(node)
            .and_then(|id| bindings.declarations.get(id))
        {
            result.decls.insert(name.clone(), *id);
        }
    }
    for (name, id) in &frame.runtime_commands {
        if let Some(id) = compiler.runtime_commands.get(id) {
            result.decls.insert(name.clone(), *id);
        }
    }
    for (name, node) in &frame.variables {
        if let Some(id) = compiler
            .var_resolution
            .get(node)
            .and_then(|id| bindings.variables.get(id))
        {
            let name = if name.starts_with(b"$") {
                name.clone()
            } else {
                [b"$".as_slice(), name].concat()
            };
            result.vars.insert(name, *id);
        }
    }
    for (name, node) in &frame.type_decls {
        if let Some(id) = super::modules::runtime_type_id(compiler, bindings, working_set, *node) {
            result.type_aliases.insert(name.clone(), id);
        }
    }
    for (name, node) in &frame.modules {
        if let Some(id) = bindings.modules.get(node) {
            result.modules.insert(name.clone(), *id);
        }
    }
    for id in &frame.hidden.runtime_commands {
        result.visibility.hide_decl_id(id);
    }
    for id in &frame.hidden.local_commands {
        if let Some(id) = bindings.declarations.get(id) {
            result.visibility.hide_decl_id(id);
        }
    }
    for id in &frame.hidden.used_runtime_commands {
        result.visibility.use_decl_id(id);
    }
    for id in &frame.hidden.used_local_commands {
        if let Some(id) = bindings.declarations.get(id) {
            result.visibility.use_decl_id(id);
        }
    }
    for name in &frame.hidden.types {
        if let Some(id) = result.type_aliases.get(name) {
            result.visibility.hide_type_alias_id(id);
        }
    }
    result
}
pub(super) fn publish(
    compiler: &Compiler,
    bindings: &RuntimeBindings,
    working_set: &mut StateWorkingSet<'_>,
) -> Result<(), Vec<SourceError>> {
    let Some(session) = compiler
        .root
        .and_then(|root| compiler.overlay_sessions.get(&root))
    else {
        return Ok(());
    };
    let _: &OverlaySession = session;
    let default_origin = working_set
        .permanent()
        .find_overlay(b"zero")
        .map(|id| working_set.permanent().get_overlay(id).origin)
        .unwrap_or(nu_protocol::ModuleId::new(0));
    let mut scope = ScopeFrame::new();
    let mut names: Vec<_> = session.overlays.keys().cloned().collect();
    names.sort();
    for name in names {
        let info = &session.overlays[&name];
        let origin = info
            .origin
            .and_then(|node| bindings.modules.get(&node))
            .copied()
            .unwrap_or(default_origin);
        let mut frame = convert(
            compiler,
            bindings,
            working_set,
            &info.frame,
            origin,
            info.prefixed,
        );
        if let Some(id) = working_set.permanent().find_overlay(&name) {
            let old = working_set.permanent().get_overlay(id);
            for (key, id) in &old.decls {
                if frame.decls.get(key) != Some(id) {
                    frame.visibility.hide_decl_id(id);
                }
            }
            for (key, id) in &old.type_aliases {
                if frame.type_aliases.get(key) != Some(id) {
                    frame.visibility.hide_type_alias_id(id);
                }
            }
            for (key, id) in &old.vars {
                if !frame.vars.contains_key(key)
                    && !session.overlays.values().any(|o| {
                        o.frame
                            .variables
                            .values()
                            .filter_map(|n| compiler.var_resolution.get(n))
                            .filter_map(|v| bindings.variables.get(v))
                            .any(|v| v == id)
                    })
                {
                    scope.hidden_vars.push(*id);
                }
            }
            for (key, id) in &old.modules {
                if !frame.modules.contains_key(key)
                    && !session.overlays.values().any(|o| {
                        o.frame
                            .modules
                            .values()
                            .filter_map(|n| bindings.modules.get(n))
                            .any(|v| v == id)
                    })
                {
                    scope.hidden_modules.push(*id);
                }
            }
        }
        if working_set
            .permanent()
            .find_overlay(&name)
            .is_some_and(|id| working_set.permanent().get_overlay(id).origin != origin)
        {
            let mut marker = nu_protocol::Module::new(crate::overlays::ORIGIN_KEY.to_vec());
            marker.imported_modules.push(origin);
            marker
                .decls
                .extend(frame.decls.iter().map(|(n, id)| (n.clone(), *id)));
            marker
                .constants
                .extend(frame.vars.iter().map(|(n, id)| (n.clone(), *id)));
            marker
                .type_aliases
                .extend(frame.type_aliases.iter().map(|(n, id)| (n.clone(), *id)));
            marker.submodules.extend(
                frame
                    .modules
                    .iter()
                    .filter(|(n, _)| n.as_slice() != crate::overlays::ORIGIN_KEY)
                    .map(|(n, id)| (n.clone(), *id)),
            );
            working_set.enter_scope();
            let id = working_set.add_module("<local-overlay-origin>", marker, vec![]);
            working_set.exit_scope();
            frame
                .modules
                .insert(crate::overlays::ORIGIN_KEY.to_vec(), id);
        }
        scope.overlays.push((name, frame));
    }
    scope.active_overlays = session
        .active
        .iter()
        .filter_map(|name| {
            scope
                .overlays
                .iter()
                .position(|(n, _)| n == name)
                .map(nu_protocol::OverlayId::new)
        })
        .collect();
    scope.removed_overlays = working_set
        .permanent()
        .scope
        .overlays
        .iter()
        .filter(|(name, _)| !session.active.contains(name))
        .map(|(name, _)| name.clone())
        .collect();
    working_set.delta.scope[0] = scope;
    Ok(())
}

#[derive(Clone)]
struct ScopeModules {
    target: DeclId,
    signature: Signature,
}
impl Command for ScopeModules {
    fn name(&self) -> &str {
        "scope modules"
    }
    fn signature(&self) -> Signature {
        self.signature.clone()
    }
    fn description(&self) -> &str {
        "Show visible modules"
    }
    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        use nu_protocol::IntoPipelineData;
        let mut result = engine
            .get_decl(self.target)
            .run(engine, stack, call, input)?
            .into_value(call.head)?;
        if let nu_protocol::Value::List { vals, .. } = &mut result {
            vals.to_mut().retain(|value|!matches!(value,nu_protocol::Value::Record{val,..} if val.get("name").and_then(|v|v.as_str().ok()).is_some_and(|name|name.as_bytes()==crate::overlays::ORIGIN_KEY)));
        }
        Ok(result.into_pipeline_data())
    }
}
