//! Completion hints are metadata, not syntax. Full imported signatures retain
//! distinctions such as directory versus string that frontend types erase.
use super::{
    CompletionAnalysis, CompletionReference, CompletionSession,
    scope::{VisibleSymbols, declared_type, name_text, visible_in},
};
use crate::{compiler::Compiler, id::NodeId, parser::AstNode, resolver::command_head_candidates};
use nu_protocol::{Flag, PositionalArg, Signature, SyntaxShape};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ParameterKey {
    Positional(usize),
    Flag(String),
}

#[derive(Clone)]
pub(crate) struct ResolvedCommand {
    pub signature: Signature,
    pub head_parts: usize,
    pub prefix_args: Vec<NodeId>,
    pub local_completions: BTreeMap<ParameterKey, NodeId>,
}

#[derive(Clone)]
pub(crate) struct ArgumentMetadata {
    pub shape: SyntaxShape,
    pub completion: Option<nu_protocol::Completion>,
    pub reference: Option<CompletionReference>,
    pub parameter: ParameterKey,
}

pub(crate) fn command_names(
    compiler: &Compiler,
    visible: &VisibleSymbols,
    session: &CompletionSession,
) -> BTreeMap<String, String> {
    let mut names: BTreeMap<_, _> = compiler
        .builtins_map
        .keys()
        .map(|name| (String::from_utf8_lossy(name).into_owned(), String::new()))
        .collect();
    for (name, signature) in &visible.runtime_commands {
        names.insert(name.clone(), signature.description.clone());
    }
    for (name, command) in &session.commands {
        names.insert(name.clone(), command.signature.description.clone());
    }
    for &keyword in crate::keywords::DIRECT_FORMS {
        names
            .entry(keyword.to_owned())
            .or_insert_with(|| "Language syntax".into());
    }
    for name in visible.commands.keys() {
        names.insert(name.clone(), String::new());
    }
    names.retain(|name, _| !visible.hidden_commands.contains(name));
    names
}

pub(crate) fn resolve(
    analysis: &CompletionAnalysis,
    visible: &VisibleSymbols,
    session: &CompletionSession,
) -> Option<ResolvedCommand> {
    let call = analysis.site.enclosing_call?;
    let call = analysis.compiler.get_call(call);
    if call.has_caret {
        return None;
    }
    resolve_parts(
        &analysis.compiler,
        &call.parts,
        visible,
        session,
        &mut HashSet::new(),
    )
}

fn resolve_parts(
    compiler: &Compiler,
    parts: &[NodeId],
    visible: &VisibleSymbols,
    session: &CompletionSession,
    seen: &mut HashSet<NodeId>,
) -> Option<ResolvedCommand> {
    for (length, name) in command_head_candidates(compiler, parts) {
        if let Some(&node) = visible.commands.get(&name) {
            match *compiler.get_node(node) {
                AstNode::Alias { old_name, .. } => {
                    if !seen.insert(node) {
                        return None;
                    }
                    let AstNode::Call(template) = *compiler.get_node(old_name) else {
                        return None;
                    };
                    let template = &compiler.calls[template.get()];
                    if template.has_caret {
                        return None;
                    }
                    let mut ancestors = Vec::new();
                    if let Some(root) = compiler.root {
                        find_ancestors(compiler, root, node, &mut ancestors);
                    }
                    let definition_scope =
                        visible_in(compiler, &ancestors, compiler.get_span(node).start, session);
                    let mut result =
                        resolve_parts(compiler, &template.parts, &definition_scope, session, seen)?;
                    result
                        .prefix_args
                        .extend_from_slice(&template.parts[result.head_parts..]);
                    result.head_parts = length;
                    return Some(result);
                }
                AstNode::Def { params, .. } | AstNode::Extern { params, .. } => {
                    let (signature, local_completions) = local_signature(compiler, name, params);
                    return Some(ResolvedCommand {
                        signature,
                        local_completions,
                        head_parts: length,
                        prefix_args: Vec::new(),
                    });
                }
                _ => {}
            }
        } else if let Some(signature) = visible.runtime_commands.get(&name) {
            return Some(ResolvedCommand {
                signature: signature.clone(),
                head_parts: length,
                prefix_args: vec![],
                local_completions: BTreeMap::new(),
            });
        } else if let Some(command) = session
            .commands
            .get(&name)
            .filter(|_| !visible.hidden_commands.contains(&name))
        {
            let signature = session
                .aliases
                .get(&name)
                .filter(|alias| {
                    matches!(alias.compiler.get_node(alias.node), AstNode::Alias { .. })
                })
                .map_or_else(
                    || command.signature.clone(),
                    |alias| alias.signature.clone(),
                );
            return Some(ResolvedCommand {
                signature,
                head_parts: length,
                prefix_args: Vec::new(),
                local_completions: BTreeMap::new(),
            });
        } else if let Some(builtin) = compiler.find_builtin(name.as_bytes()) {
            let signature = compiler
                .builtin_signatures
                .get(&builtin)
                .cloned()
                .unwrap_or_else(|| Signature::new(&name));
            return Some(ResolvedCommand {
                signature,
                head_parts: length,
                prefix_args: Vec::new(),
                local_completions: BTreeMap::new(),
            });
        }
    }
    None
}

/// Freeze an accepted alias's definition-site argument hints. Fixed prefix
/// arguments are consumed once, while its AstNode arena remains session-owned.
pub(crate) fn committed_alias_signature(
    compiler: &Compiler,
    node: NodeId,
    bindings: &crate::runtime::RuntimeBindings,
    session: &CompletionSession,
) -> Option<Signature> {
    let AstNode::Alias { new_name, old_name } = *compiler.get_node(node) else {
        return None;
    };
    let mut ancestors = Vec::new();
    find_ancestors(compiler, compiler.root?, node, &mut ancestors);
    let visible = visible_in(compiler, &ancestors, compiler.get_span(node).start, session);
    let call = compiler.get_call(old_name);
    if call.has_caret {
        return Some(Signature::new(name_text(compiler, new_name)?).allows_unknown_args());
    }
    let mut resolved = resolve_parts(
        compiler,
        &call.parts,
        &visible,
        session,
        &mut HashSet::new(),
    )?;
    resolved
        .prefix_args
        .extend_from_slice(&call.parts[resolved.head_parts..]);
    for (key, completion) in &resolved.local_completions {
        let id = compiler
            .decl_resolution
            .get(completion)
            .and_then(|id| bindings.declarations.get(id))
            .copied()
            .or_else(|| {
                name_text(compiler, *completion).and_then(|name| {
                    session
                        .commands
                        .get(&name)
                        .and_then(|command| command.declaration)
                })
            });
        if let Some(id) = id {
            match key {
                ParameterKey::Positional(index) => {
                    if let Some(param) = resolved
                        .signature
                        .required_positional
                        .iter_mut()
                        .chain(&mut resolved.signature.optional_positional)
                        .chain(resolved.signature.rest_positional.iter_mut())
                        .nth(*index)
                    {
                        param.completion = Some(nu_protocol::Completion::Command(id));
                    }
                }
                ParameterKey::Flag(name) => {
                    if let Some(flag) = resolved
                        .signature
                        .named
                        .iter_mut()
                        .find(|flag| flag.long == *name)
                    {
                        flag.completion = Some(nu_protocol::Completion::Command(id));
                    }
                }
            }
        }
    }
    let mut positional = 0;
    let mut pending: Option<Flag> = None;
    let mut used = HashSet::new();
    for &arg in &resolved.prefix_args {
        if let AstNode::NamedValue { name, .. } = *compiler.get_node(arg) {
            for flag in flags_for_node(compiler, name, &resolved.signature) {
                used.insert((flag.long, flag.short));
            }
            pending = None;
        } else if matches!(
            compiler.get_node(arg),
            AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_)
        ) {
            let flags = flags_for_node(compiler, arg, &resolved.signature);
            for flag in &flags {
                used.insert((flag.long.clone(), flag.short));
            }
            pending = flags
                .into_iter()
                .next_back()
                .filter(|flag| flag.arg.is_some());
        } else if pending.take().is_none() {
            positional += 1;
        }
    }
    let required = positional.min(resolved.signature.required_positional.len());
    resolved.signature.required_positional.drain(..required);
    let optional = (positional - required).min(resolved.signature.optional_positional.len());
    resolved.signature.optional_positional.drain(..optional);
    resolved
        .signature
        .named
        .retain(|flag| !used.contains(&(flag.long.clone(), flag.short)));
    if let Some(flag) = pending
        && let Some(shape) = flag.arg
    {
        let mut argument = PositionalArg::new(flag.long, shape);
        argument.completion = flag.completion;
        resolved.signature.required_positional.insert(0, argument);
    }
    resolved.signature.name = name_text(compiler, new_name)?;
    Some(resolved.signature)
}

fn find_ancestors(
    compiler: &Compiler,
    node: NodeId,
    target: NodeId,
    path: &mut Vec<NodeId>,
) -> bool {
    path.push(node);
    if node == target {
        return true;
    }
    for child in super::site::children(compiler, node) {
        if find_ancestors(compiler, child, target, path) {
            return true;
        }
    }
    path.pop();
    false
}

fn local_shape(compiler: &Compiler, ty: Option<NodeId>) -> SyntaxShape {
    let Some(ty) = ty else {
        return SyntaxShape::Any;
    };
    if let AstNode::Type { name, .. } = *compiler.get_node(ty) {
        match compiler.node_as_str(name) {
            "directory" => return SyntaxShape::Directory,
            "path" | "filepath" => return SyntaxShape::Filepath,
            _ => {}
        }
    }
    declared_type(compiler, ty, 0).to_shape()
}

pub(crate) fn local_signature(
    compiler: &Compiler,
    name: String,
    params: NodeId,
) -> (Signature, BTreeMap<ParameterKey, NodeId>) {
    let mut signature = Signature::new(name);
    let mut completions = BTreeMap::new();
    let AstNode::Params(id) = *compiler.get_node(params) else {
        return (signature, completions);
    };
    let mut position = 0;
    for &node in &compiler.params[id.get()].nodes {
        match *compiler.get_node(node) {
            AstNode::PosParam {
                name,
                ty,
                custom_completion,
                ..
            }
            | AstNode::RestParam {
                name,
                ty,
                custom_completion,
            } => {
                let Some(name) = name_text(compiler, name) else {
                    continue;
                };
                let positional = PositionalArg::new(name, local_shape(compiler, ty));
                if let Some(completion) = custom_completion {
                    completions.insert(ParameterKey::Positional(position), completion);
                }
                if matches!(compiler.get_node(node), AstNode::RestParam { .. }) {
                    signature.rest_positional = Some(positional);
                } else if matches!(
                    compiler.get_node(node),
                    AstNode::PosParam {
                        is_optional: true,
                        ..
                    } | AstNode::PosParam {
                        default: Some(_),
                        ..
                    }
                ) {
                    signature.optional_positional.push(positional);
                } else {
                    signature.required_positional.push(positional);
                }
                position += 1;
            }
            AstNode::FlagParam {
                long,
                short,
                ty,
                custom_completion,
                ..
            } => {
                let AstNode::FlagLong(name) = *compiler.get_node(long) else {
                    continue;
                };
                let Some(name) = name_text(compiler, name) else {
                    continue;
                };
                if let Some(completion) = custom_completion {
                    completions.insert(ParameterKey::Flag(name.clone()), completion);
                }
                signature.named.push(Flag {
                    long: name,
                    short: short
                        .and_then(|n| flag_name(compiler, n))
                        .and_then(|s| s.chars().next()),
                    arg: Some(local_shape(compiler, ty)),
                    required: false,
                    desc: String::new(),
                    completion: None,
                    var_id: None,
                    default_value: None,
                });
            }
            AstNode::SwitchFlagParam { long, short } => {
                let AstNode::FlagLong(name) = *compiler.get_node(long) else {
                    continue;
                };
                let Some(name) = name_text(compiler, name) else {
                    continue;
                };
                signature.named.push(Flag {
                    long: name,
                    short: short
                        .and_then(|n| flag_name(compiler, n))
                        .and_then(|s| s.chars().next()),
                    arg: None,
                    required: false,
                    desc: String::new(),
                    completion: None,
                    var_id: None,
                    default_value: None,
                });
            }
            _ => {}
        }
    }
    (signature, completions)
}

pub(crate) fn flag_name(compiler: &Compiler, node: NodeId) -> Option<String> {
    match *compiler.get_node(node) {
        AstNode::FlagLong(name) | AstNode::FlagShort(name) | AstNode::FlagShortGroup(name) => {
            name_text(compiler, name)
        }
        _ => None,
    }
}

pub(crate) fn flags_for_node(
    compiler: &Compiler,
    node: NodeId,
    signature: &Signature,
) -> Vec<Flag> {
    let Some(name) = flag_name(compiler, node) else {
        return Vec::new();
    };
    match compiler.get_node(node) {
        AstNode::FlagLong(_) => signature.get_long_flag(&name).into_iter().collect(),
        _ => name
            .chars()
            .filter_map(|short| signature.get_short_flag(short))
            .collect(),
    }
}

impl ResolvedCommand {
    pub fn positional(&self, index: usize) -> Option<ArgumentMetadata> {
        let param = self.signature.get_positional(index)?;
        let rest =
            self.signature.required_positional.len() + self.signature.optional_positional.len();
        let key = ParameterKey::Positional(index.min(rest));
        Some(ArgumentMetadata {
            parameter: ParameterKey::Positional(index),
            shape: param.shape.clone(),
            completion: param.completion.clone(),
            reference: self
                .local_completions
                .get(&key)
                .copied()
                .map(CompletionReference::Local)
                .or(match &param.completion {
                    Some(nu_protocol::Completion::Command(id)) => {
                        Some(CompletionReference::Runtime(*id))
                    }
                    _ => None,
                }),
        })
    }
    pub fn flag(&self, flag: &Flag) -> Option<ArgumentMetadata> {
        Some(ArgumentMetadata {
            parameter: ParameterKey::Flag(if flag.long.is_empty() {
                flag.short
                    .map(|short| short.to_string())
                    .unwrap_or_default()
            } else {
                flag.long.clone()
            }),
            shape: flag.arg.clone()?,
            completion: flag.completion.clone(),
            reference: self
                .local_completions
                .get(&ParameterKey::Flag(flag.long.clone()))
                .copied()
                .map(CompletionReference::Local)
                .or(match &flag.completion {
                    Some(nu_protocol::Completion::Command(id)) => {
                        Some(CompletionReference::Runtime(*id))
                    }
                    _ => None,
                }),
        })
    }
}
