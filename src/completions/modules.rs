//! Syntax-only module hints; editing never prepares files or evaluates commands.
use super::{
    SessionVariable,
    scope::{VisibleSymbols, VisibleVariable},
};
use crate::{compiler::Compiler, id::NodeId, parser::AstNode};
use nu_protocol::{Signature, Type, Value};
use std::collections::BTreeMap;
#[derive(Clone, Default)]
pub(crate) struct ModuleHint {
    pub name: String,
    pub commands: BTreeMap<String, NodeId>,
    pub runtime_commands: BTreeMap<String, Signature>,
    pub variables: BTreeMap<String, SessionVariable>,
    pub types: Vec<String>,
    pub modules: BTreeMap<String, ModuleHint>,
}
pub(crate) fn cached(session: &super::CompletionSession) -> BTreeMap<String, ModuleHint> {
    let mut result = BTreeMap::new();
    if let Some((engine, _)) = &session.runtime {
        for overlay in engine.active_overlays(&[]) {
            let modules: Vec<_> = crate::overlays::metadata_frame(engine, overlay)
                .map(|m| m.submodules.iter().collect())
                .unwrap_or_else(|| overlay.modules.iter().collect());
            for (name, id) in modules {
                if name.as_slice() != crate::overlays::ORIGIN_KEY {
                    let name = String::from_utf8_lossy(name).into_owned();
                    result.insert(name.clone(), from_runtime(engine, *id, name, 0));
                }
            }
        }
    }
    result
}
pub(crate) fn from_runtime(
    engine: &nu_protocol::engine::EngineState,
    id: nu_protocol::ModuleId,
    name: String,
    depth: usize,
) -> ModuleHint {
    let mut result = ModuleHint {
        name,
        ..Default::default()
    };
    if depth > 64 {
        return result;
    }
    let module = engine.get_module(id);
    for (name, id) in &module.decls {
        result.runtime_commands.insert(
            String::from_utf8_lossy(name).into_owned(),
            engine.get_decl(*id).signature(),
        );
    }
    if let Some(id) = module.main {
        result
            .runtime_commands
            .insert("main".into(), engine.get_decl(id).signature());
    }
    for (name, id) in &module.constants {
        let value = engine.get_constant(*id).cloned();
        result.variables.insert(
            String::from_utf8_lossy(name).into_owned(),
            SessionVariable {
                ty: engine.get_var(*id).ty.clone(),
                value,
            },
        );
    }
    result.types = module
        .type_aliases
        .keys()
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .collect();
    for (name, id) in &module.submodules {
        let name = String::from_utf8_lossy(name).into_owned();
        result
            .modules
            .insert(name.clone(), from_runtime(engine, *id, name, depth + 1));
    }
    result
}
pub(crate) fn inline(
    compiler: &Compiler,
    name: String,
    body: NodeId,
    outer: &BTreeMap<String, ModuleHint>,
    depth: usize,
) -> ModuleHint {
    let mut result = ModuleHint {
        name,
        ..Default::default()
    };
    if depth > 64 {
        return result;
    }
    let mut available = outer.clone();
    for &node in &compiler.get_block(body).nodes {
        let (node, export) = match *compiler.get_node(node) {
            AstNode::Export(Some(inner)) => (inner, true),
            _ => (node, false),
        };
        if let AstNode::Module {
            name,
            block: Some(block),
        } = *compiler.get_node(node)
        {
            let name = String::from_utf8_lossy(&crate::modules::text(compiler, name)).into_owned();
            let hint = inline(compiler, name.clone(), block, &available, depth + 1);
            available.insert(name.clone(), hint.clone());
            if export {
                result.modules.insert(name, hint);
            }
            continue;
        }
        if !export {
            continue;
        }
        match *compiler.get_node(node) {
            AstNode::Def { name, .. }
            | AstNode::Extern { name, .. }
            | AstNode::Alias { new_name: name, .. } => {
                if let Some(name) = super::scope::name_text(compiler, name) {
                    result.commands.insert(name, node);
                }
            }
            AstNode::Const {
                variable_name,
                initializer,
                ty,
            } => {
                if let Some(name) = super::scope::name_text(compiler, variable_name) {
                    result.variables.insert(
                        name.trim_start_matches('$').into(),
                        SessionVariable {
                            ty: ty.map_or_else(
                                || super::scope::inferred_type(compiler, initializer, 0),
                                |t| super::scope::declared_type(compiler, t, 0),
                            ),
                            value: super::members::literal_value(compiler, initializer, 0),
                        },
                    );
                }
            }
            AstNode::TypeAlias { name, .. } => {
                if let Some(name) = super::scope::name_text(compiler, name) {
                    result.types.push(name);
                }
            }
            AstNode::Use { head, members } => {
                let head =
                    String::from_utf8_lossy(&crate::modules::text(compiler, head)).into_owned();
                if let Some(module) = available.get(&head) {
                    let mut selected = ModuleHint::default();
                    select(
                        compiler,
                        module,
                        &compiler.calls[members.get()].parts,
                        &mut selected,
                        0,
                    );
                    result.commands.extend(selected.commands);
                    result.runtime_commands.extend(selected.runtime_commands);
                    result.variables.extend(selected.variables);
                    result.modules.extend(selected.modules);
                    result.types.extend(selected.types);
                }
            }
            _ => {}
        }
    }
    result
}
pub(crate) fn select(
    compiler: &Compiler,
    module: &ModuleHint,
    pattern: &[NodeId],
    result: &mut ModuleHint,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    if pattern.is_empty() {
        for (name, node) in &module.commands {
            result.commands.insert(
                if name == "main" {
                    module.name.clone()
                } else {
                    format!("{} {name}", module.name)
                },
                *node,
            );
        }
        for (name, signature) in &module.runtime_commands {
            let name = if name == "main" {
                module.name.clone()
            } else {
                format!("{} {name}", module.name)
            };
            let mut signature = signature.clone();
            signature.name = name.clone();
            result.runtime_commands.insert(name, signature);
        }
        result.modules.insert(module.name.clone(), module.clone());
        if !module.variables.is_empty() {
            let value = module
                .variables
                .iter()
                .map(|(name, var)| Some((name.clone(), var.value.clone()?)))
                .collect::<Option<nu_protocol::Record>>()
                .map(|r| Value::record(r, nu_protocol::Span::unknown()));
            result.variables.insert(
                String::from_utf8_lossy(&crate::modules::variable_namespace(
                    module.name.as_bytes(),
                ))
                .into_owned(),
                SessionVariable {
                    ty: value.as_ref().map_or(Type::Any, Value::get_type),
                    value,
                },
            );
        }
        return;
    }
    let first = pattern[0];
    if let AstNode::List(list) = *compiler.get_node(first) {
        for &node in &compiler.lists[list.get()].items {
            select(compiler, module, &[node], result, depth + 1);
        }
        return;
    }
    let name = String::from_utf8_lossy(&crate::modules::text(compiler, first)).into_owned();
    if pattern.len() > 1 {
        if let Some(sub) = module.modules.get(&name) {
            select(compiler, sub, &pattern[1..], result, depth + 1);
        }
        return;
    }
    if name == "*" {
        for (name, node) in &module.commands {
            result.commands.insert(
                if name == "main" {
                    module.name.clone()
                } else {
                    name.clone()
                },
                *node,
            );
        }
        for (name, signature) in &module.runtime_commands {
            let name = if name == "main" {
                module.name.clone()
            } else {
                name.clone()
            };
            let mut signature = signature.clone();
            signature.name = name.clone();
            result.runtime_commands.insert(name, signature);
        }
        result.variables.extend(module.variables.clone());
        result.types.extend(module.types.clone());
        for sub in module.modules.values() {
            select(compiler, sub, &[], result, depth + 1);
        }
        return;
    }
    if let Some(node) = module.commands.get(&name) {
        result.commands.insert(
            if name == "main" {
                module.name.clone()
            } else {
                name.clone()
            },
            *node,
        );
    }
    if let Some(signature) = module.runtime_commands.get(&name) {
        let name = if name == "main" {
            module.name.clone()
        } else {
            name.clone()
        };
        let mut signature = signature.clone();
        signature.name = name.clone();
        result.runtime_commands.insert(name, signature);
    }
    if let Some(var) = module.variables.get(&name) {
        result.variables.insert(name.clone(), var.clone());
    }
    if module.types.contains(&name) {
        result.types.push(name.clone());
    }
    if let Some(sub) = module.modules.get(&name) {
        select(compiler, sub, &[], result, depth + 1);
    }
}
pub(crate) fn apply(
    compiler: &Compiler,
    node: NodeId,
    modules: &mut BTreeMap<String, ModuleHint>,
    visible: &mut VisibleSymbols,
) {
    let (head, members, hide) = match *compiler.get_node(node) {
        AstNode::Use { head, members } => (head, members, false),
        AstNode::Hide { head, members } => (head, members, true),
        _ => return,
    };
    let name = String::from_utf8_lossy(&crate::modules::text(compiler, head)).into_owned();
    let pattern = &compiler.calls[members.get()].parts;
    if let Some(module) = modules.get(&name) {
        let mut selected = ModuleHint::default();
        select(compiler, module, pattern, &mut selected, 0);
        if hide {
            let mut names: Vec<_> = selected
                .commands
                .keys()
                .chain(selected.runtime_commands.keys())
                .cloned()
                .collect();
            if pattern.is_empty() {
                names.extend(
                    module
                        .commands
                        .keys()
                        .chain(module.runtime_commands.keys())
                        .cloned(),
                );
            }
            for name in names {
                visible.commands.remove(&name);
                visible.runtime_commands.remove(&name);
                visible.hidden_commands.insert(name);
            }
        } else {
            for name in selected
                .commands
                .keys()
                .chain(selected.runtime_commands.keys())
            {
                visible.hidden_commands.remove(name);
            }
            visible.commands.extend(selected.commands);
            visible.runtime_commands.extend(selected.runtime_commands);
            visible.variables.extend(
                selected
                    .variables
                    .into_iter()
                    .map(|(name, metadata)| (name, VisibleVariable { metadata })),
            );
            modules.extend(selected.modules);
        }
    } else if hide {
        visible.commands.remove(&name);
        visible.runtime_commands.remove(&name);
        visible.hidden_commands.insert(name);
    }
}

pub(crate) fn import_candidates(
    analysis: &super::CompletionAnalysis,
    visible: &VisibleSymbols,
    session: &super::CompletionSession,
) -> Option<Vec<super::CompletionCandidate>> {
    if matches!(
        analysis.site.kind,
        super::SiteKind::Variable | super::SiteKind::Member
    ) {
        return None;
    }
    let compiler = &analysis.compiler;
    let node = analysis.site.contexts.iter().rev().copied().find(|node| {
        matches!(
            compiler.get_node(*node),
            AstNode::Use { .. } | AstNode::Hide { .. }
        )
    })?;
    let (head, members) = match *compiler.get_node(node) {
        AstNode::Use { head, members } | AstNode::Hide { head, members } => (head, members),
        _ => return None,
    };
    let cursor = analysis.buffer_span.start + analysis.cursor;
    let mut names = vec![];
    if cursor <= compiler.get_span(head).end {
        names.extend(visible.modules.keys().cloned());
        if matches!(compiler.get_node(node), AstNode::Hide { .. }) {
            names.extend(
                visible
                    .commands
                    .keys()
                    .chain(visible.runtime_commands.keys())
                    .chain(session.commands.keys())
                    .cloned(),
            );
        }
    } else {
        let name = String::from_utf8_lossy(&crate::modules::text(compiler, head)).into_owned();
        let mut module = visible.modules.get(&name)?;
        for &member in &compiler.calls[members.get()].parts {
            if compiler.get_span(member).end < cursor {
                if let Some(sub) = module.modules.get(
                    &String::from_utf8_lossy(&crate::modules::text(compiler, member)).into_owned(),
                ) {
                    module = sub;
                } else {
                    break;
                }
            }
        }
        names.extend(
            module
                .commands
                .keys()
                .chain(module.runtime_commands.keys())
                .chain(module.variables.keys())
                .chain(module.modules.keys())
                .cloned(),
        );
        names.extend(module.types.clone());
        names.push("*".into());
    }
    names.sort();
    names.dedup();
    Some(
        names
            .into_iter()
            .filter(|name| name.starts_with(&analysis.site.prefix))
            .map(|name| super::CompletionCandidate {
                replacement: name,
                range: analysis.site.replacement.clone(),
                kind: super::CompletionKind::Value,
                description: Some("Module import".into()),
                append_whitespace: true,
            })
            .collect(),
    )
}
