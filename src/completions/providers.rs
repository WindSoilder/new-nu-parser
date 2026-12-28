//! Semantic routing and candidate generation over an AstNode completion site.
use super::{
    CompletionAnalysis, CompletionCandidate, CompletionKind, CompletionRequest, CompletionResponse,
    CompletionSession, ProviderOutcome, SiteKind, analyze, analyze_with_compiler,
    metadata::{self, ArgumentMetadata, ResolvedCommand},
    paths::{self, PathFilter},
    scope::{self, VisibleSymbols},
};
use crate::{compiler::Compiler, id::NodeId, parser::AstNode};
use nu_protocol::{BuiltinCompletion, Completion, Flag, SyntaxShape};
use std::collections::{BTreeSet, HashSet};

/// Complete one buffer against an immutable snapshot. No submitted code is
/// executed, no runtime working set is committed, and process cwd is unchanged.
pub fn complete(
    request: CompletionRequest<'_>,
    session: &CompletionSession,
) -> Vec<CompletionCandidate> {
    complete_with_diagnostics(request, session).candidates
}

/// Complete while retaining nonfatal failures from explicitly selected custom
/// completers. Parsing and provider errors never terminate the host REPL.
pub fn complete_with_diagnostics(
    request: CompletionRequest<'_>,
    session: &CompletionSession,
) -> CompletionResponse {
    let analysis = analyze(request.line, request.cursor);
    complete_response(&analysis, request.line, session)
}

/// Supply copied frontend metadata, preserving the normal compiler-global span
/// namespace while returning edits relative to this request's buffer.
pub fn complete_with_compiler(
    compiler: Compiler,
    request: CompletionRequest<'_>,
    session: &CompletionSession,
) -> Vec<CompletionCandidate> {
    let analysis = analyze_with_compiler(compiler, request.line, request.cursor);
    complete_analysis(&analysis, request.line, session)
}

/// Enrich already recovered syntax. This entry point is also useful to hosts
/// that display completeness/diagnostics alongside a completion menu.
pub fn complete_analysis(
    analysis: &CompletionAnalysis,
    line: &str,
    session: &CompletionSession,
) -> Vec<CompletionCandidate> {
    complete_response(analysis, line, session).candidates
}

fn complete_response(
    analysis: &CompletionAnalysis,
    line: &str,
    session: &CompletionSession,
) -> CompletionResponse {
    let mut diagnostics = Vec::new();
    let visible = scope::visible(analysis, session);
    let resolved = metadata::resolve(analysis, &visible, session);
    if let Some(candidates) = super::overlays::candidates(analysis, &visible) {
        return CompletionResponse {
            candidates,
            diagnostics,
        };
    }
    if let Some(candidates) = super::modules::import_candidates(analysis, &visible, session) {
        return CompletionResponse {
            candidates,
            diagnostics,
        };
    }
    let mut suggestions = match analysis.site.kind {
        SiteKind::None => Vec::new(),
        SiteKind::Member => super::members::fetch(analysis, line, session, &visible),
        SiteKind::Variable => variables(analysis, &visible),
        SiteKind::Redirection => paths::fetch(analysis, line, session, PathFilter::Files),
        SiteKind::Flag => resolved.as_ref().map_or_else(Vec::new, |command| {
            let fallback = || flags(analysis, command);
            if let Some(nu_protocol::CommandWideCompleter::Command(id)) = command.signature.complete
            {
                let metadata = ArgumentMetadata {
                    shape: SyntaxShape::String,
                    completion: None,
                    reference: Some(super::CompletionReference::Runtime(id)),
                    parameter: metadata::ParameterKey::Flag(
                        analysis.site.prefix.trim_start_matches('-').to_owned(),
                    ),
                };
                match super::custom::fetch(analysis, line, session, &visible, &metadata) {
                    Ok(ProviderOutcome::Answer(values)) => values,
                    Ok(ProviderOutcome::Contribute(mut values)) => {
                        values.extend(fallback());
                        values
                    }
                    Ok(ProviderOutcome::Decline) => fallback(),
                    Err(error) => {
                        diagnostics.push(error);
                        Vec::new()
                    }
                }
            } else {
                fallback()
            }
        }),
        SiteKind::Command | SiteKind::Argument => {
            let mut result = commands(analysis, line, &visible, session);
            if analysis.site.kind == SiteKind::Argument {
                let metadata = argument_metadata(analysis, resolved.as_ref())
                    .or_else(|| {
                        resolved
                            .as_ref()
                            .filter(|command| command.signature.complete.is_some())
                            .map(|_| ArgumentMetadata {
                                shape: SyntaxShape::Any,
                                completion: None,
                                reference: None,
                                parameter: metadata::ParameterKey::Positional(0),
                            })
                    })
                    .map(|mut metadata| {
                        if metadata.reference.is_none()
                            && metadata.completion.is_none()
                            && let Some(nu_protocol::CommandWideCompleter::Command(id)) = resolved
                                .as_ref()
                                .and_then(|command| command.signature.complete)
                        {
                            metadata.reference = Some(super::CompletionReference::Runtime(id));
                        }
                        metadata
                    });
                let mut dynamic_answer = false;
                let outcome =
                    metadata.map_or(ProviderOutcome::Decline, |metadata| {
                        if let Some(command) = resolved.as_ref() {
                            match super::dynamic::fetch(
                                analysis, line, session, &visible, command, &metadata,
                            ) {
                                Ok(ProviderOutcome::Decline) => {}
                                Ok(outcome) => {
                                    dynamic_answer = true;
                                    return outcome;
                                }
                                Err(error) => diagnostics.push(error),
                            }
                        }
                        if metadata.reference.is_some() {
                            match super::custom::fetch(analysis, line, session, &visible, &metadata)
                            {
                                Ok(ProviderOutcome::Decline) => ProviderOutcome::Answer(
                                    shape_values(analysis, line, session, &metadata.shape),
                                ),
                                Ok(outcome) => outcome,
                                Err(error) => {
                                    diagnostics.push(error);
                                    ProviderOutcome::Answer(Vec::new())
                                }
                            }
                        } else {
                            argument_values(analysis, line, session, &visible, &metadata)
                        }
                    });
                match outcome {
                    ProviderOutcome::Answer(values) if dynamic_answer => result = values,
                    ProviderOutcome::Answer(values) => result.extend(values),
                    ProviderOutcome::Contribute(values) => {
                        result.extend(values);
                        result.extend(paths::fetch(analysis, line, session, PathFilter::Files));
                    }
                    ProviderOutcome::Decline => {
                        // A fully resolved command with no remaining parameter
                        // does not request arbitrary file arguments.
                        if resolved
                            .as_ref()
                            .is_none_or(|command| command.signature.allows_unknown_args)
                        {
                            result.extend(paths::fetch(analysis, line, session, PathFilter::Files));
                        }
                    }
                }
            }
            result
        }
    };
    suggestions.sort_by(|a, b| {
        (&a.replacement, a.range.start, a.range.end).cmp(&(
            &b.replacement,
            b.range.start,
            b.range.end,
        ))
    });
    suggestions.dedup_by(|a, b| a.range == b.range && a.replacement == b.replacement);
    suggestions.retain(|candidate| {
        candidate.range.start <= candidate.range.end
            && candidate.range.end <= line.len()
            && line.is_char_boundary(candidate.range.start)
            && line.is_char_boundary(candidate.range.end)
    });
    CompletionResponse {
        candidates: suggestions,
        diagnostics,
    }
}

fn variables(analysis: &CompletionAnalysis, visible: &VisibleSymbols) -> Vec<CompletionCandidate> {
    let mut names: BTreeSet<_> = visible.variables.keys().cloned().collect();
    names.extend(["env".into(), "in".into(), "nu".into()]);
    names
        .into_iter()
        .filter_map(|name| {
            let text = format!("${name}");
            text.starts_with(&analysis.site.prefix)
                .then(|| CompletionCandidate {
                    replacement: text,
                    range: analysis.site.replacement.clone(),
                    kind: CompletionKind::Variable,
                    description: visible
                        .variables
                        .get(&name)
                        .map(|v| v.metadata.ty.to_string()),
                    append_whitespace: false,
                })
        })
        .collect()
}

fn commands(
    analysis: &CompletionAnalysis,
    line: &str,
    visible: &VisibleSymbols,
    session: &CompletionSession,
) -> Vec<CompletionCandidate> {
    let mut before = String::new();
    let mut external = false;
    if let Some(call) = analysis.site.enclosing_call {
        let call = analysis.compiler.get_call(call);
        external = call.has_caret;
        let part = analysis.site.part_index.unwrap_or(0);
        if external && part > 0 {
            return Vec::new();
        }
        for &node in &call.parts[..part.min(call.parts.len())] {
            if !matches!(analysis.compiler.get_node(node), AstNode::Name) {
                return Vec::new();
            }
            before.push_str(analysis.compiler.node_as_str(node));
            before.push(' ');
        }
    } else if analysis.site.kind != SiteKind::Command {
        return Vec::new();
    }
    let phrase = format!("{before}{}", analysis.site.prefix);
    if before.is_empty() && phrase.contains(std::path::is_separator) {
        return paths::fetch(analysis, line, session, PathFilter::Executables);
    }
    let mut names = if external {
        Default::default()
    } else {
        metadata::command_names(&analysis.compiler, visible, session)
    };
    let mut executable_names = BTreeSet::new();
    if before.is_empty() {
        for name in paths::executables(session) {
            if !names.contains_key(&name) {
                executable_names.insert(name.clone());
            }
            names.entry(name).or_default();
        }
        if external {
            for (name, command) in &session.commands {
                if command.external {
                    names.entry(name.clone()).or_default();
                }
            }
        }
    }
    names
        .into_iter()
        .filter_map(|(name, description)| {
            if !name.starts_with(&phrase) {
                return None;
            }
            let replacement = name.strip_prefix(&before)?.to_owned();
            if external || executable_names.contains(&name) {
                let mut candidate = paths::value_candidate(
                    analysis,
                    line,
                    &replacement,
                    CompletionKind::Command,
                    true,
                );
                if !external && paths::needs_quotes(&replacement) {
                    candidate.replacement.insert(0, '^');
                }
                candidate.description = (!description.is_empty()).then_some(description);
                return Some(candidate);
            }
            Some(CompletionCandidate {
                replacement,
                range: analysis.site.replacement.clone(),
                kind: CompletionKind::Command,
                description: (!description.is_empty()).then_some(description),
                append_whitespace: true,
            })
        })
        .collect()
}

fn flag_node(compiler: &Compiler, node: NodeId) -> Option<NodeId> {
    match compiler.get_node(node) {
        AstNode::NamedValue { name, .. } => Some(*name),
        AstNode::FlagLong(_) | AstNode::FlagShort(_) | AstNode::FlagShortGroup(_) => Some(node),
        _ => None,
    }
}

fn flags(analysis: &CompletionAnalysis, command: &ResolvedCommand) -> Vec<CompletionCandidate> {
    let Some(call) = analysis.site.enclosing_call else {
        return Vec::new();
    };
    let call = analysis.compiler.get_call(call);
    let current = analysis.site.part_index;
    let mut used = HashSet::new();
    for (index, &node) in call.parts.iter().enumerate().skip(command.head_parts) {
        if current == Some(index) {
            continue;
        }
        if let Some(node) = flag_node(&analysis.compiler, node) {
            for flag in metadata::flags_for_node(&analysis.compiler, node, &command.signature) {
                used.insert((flag.long, flag.short));
            }
        }
    }
    for &node in &command.prefix_args {
        if let Some(node) = flag_node(&analysis.compiler, node) {
            for flag in metadata::flags_for_node(&analysis.compiler, node, &command.signature) {
                used.insert((flag.long, flag.short));
            }
        }
    }
    let prefix = &analysis.site.prefix;
    let mut result = Vec::new();
    for flag in &command.signature.named {
        if used.contains(&(flag.long.clone(), flag.short)) {
            continue;
        }
        let mut texts = Vec::new();
        if !flag.long.is_empty() {
            texts.push(format!("--{}", flag.long));
        }
        if let Some(short) = flag.short {
            if prefix.starts_with('-') && !prefix.starts_with("--") && prefix.chars().count() > 2 {
                let split = prefix
                    .char_indices()
                    .next_back()
                    .map_or(1, |(index, _)| index);
                let (fixed, needle) = prefix.split_at(split);
                if short.to_string().starts_with(needle)
                    && fixed[1..].chars().all(|ch| {
                        command
                            .signature
                            .get_short_flag(ch)
                            .is_some_and(|flag| flag.arg.is_none())
                    })
                    && !fixed[1..].contains(short)
                {
                    texts.push(format!("{fixed}{short}"));
                }
            } else {
                texts.push(format!("-{short}"));
            }
        }
        for text in texts {
            if text.starts_with(prefix) {
                result.push(CompletionCandidate {
                    replacement: text,
                    range: analysis.site.replacement.clone(),
                    kind: CompletionKind::Flag,
                    description: (!flag.desc.is_empty()).then(|| flag.desc.clone()),
                    append_whitespace: true,
                });
            }
        }
    }
    result
}

/// Bind the active AstNode slot to a parameter without validating missing or
/// malformed other arguments. Alias prefix arguments participate in indexing.
pub(crate) fn argument_metadata(
    analysis: &CompletionAnalysis,
    command: Option<&ResolvedCommand>,
) -> Option<ArgumentMetadata> {
    let command = command?;
    let call = analysis.compiler.get_call(analysis.site.enclosing_call?);
    let active = analysis.site.part_index?;
    if active < command.head_parts {
        return None;
    }
    if let Some(flag) = analysis.site.preceding_flag {
        let flags = metadata::flags_for_node(&analysis.compiler, flag, &command.signature);
        if let Some(flag) = flags.last()
            && flag.arg.is_some()
        {
            return command.flag(flag);
        }
    }
    let mut positional = 0;
    let mut pending: Option<Flag> = None;
    for &node in command
        .prefix_args
        .iter()
        .chain(call.parts[command.head_parts..active.min(call.parts.len())].iter())
    {
        if let AstNode::NamedValue { name, .. } = *analysis.compiler.get_node(node) {
            let _ = metadata::flags_for_node(&analysis.compiler, name, &command.signature);
            pending = None;
        } else if let Some(flag) = flag_node(&analysis.compiler, node) {
            pending = metadata::flags_for_node(&analysis.compiler, flag, &command.signature)
                .into_iter()
                .next_back()
                .filter(|flag| flag.arg.is_some());
        } else if pending.take().is_none() {
            positional += 1;
        }
    }
    if let Some(flag) = pending {
        command.flag(&flag)
    } else {
        command.positional(positional)
    }
}

fn argument_values(
    analysis: &CompletionAnalysis,
    line: &str,
    session: &CompletionSession,
    visible: &VisibleSymbols,
    metadata: &ArgumentMetadata,
) -> ProviderOutcome {
    match &metadata.completion {
        Some(Completion::List(values)) => {
            let values: Vec<&str> = match values {
                nu_utils::NuCow::Borrowed(values) => values.to_vec(),
                nu_utils::NuCow::Owned(values) => values.iter().map(String::as_str).collect(),
            };
            return ProviderOutcome::Answer(
                values
                    .into_iter()
                    .filter(|value| value.starts_with(&paths::decoded_prefix(analysis)))
                    .map(|value| {
                        paths::value_candidate(analysis, line, value, CompletionKind::Value, true)
                    })
                    .collect(),
            );
        }
        Some(Completion::Builtin(kind)) => {
            return ProviderOutcome::Answer(match kind {
                BuiltinCompletion::EnvVar => session
                    .environment
                    .keys()
                    .filter(|name| name.starts_with(&analysis.site.prefix))
                    .map(|name| {
                        paths::value_candidate(analysis, line, name, CompletionKind::Variable, true)
                    })
                    .collect(),
                BuiltinCompletion::Command { internal_only } => {
                    let mut names = metadata::command_names(&analysis.compiler, visible, session);
                    if !internal_only {
                        for name in paths::executables(session) {
                            names.entry(name).or_default();
                        }
                    }
                    names
                        .into_iter()
                        .filter(|(name, _)| name.starts_with(&analysis.site.prefix))
                        .map(|(name, description)| {
                            let mut candidate = paths::value_candidate(
                                analysis,
                                line,
                                &name,
                                CompletionKind::Command,
                                true,
                            );
                            candidate.description =
                                (!description.is_empty()).then_some(description);
                            candidate
                        })
                        .collect()
                }
                BuiltinCompletion::NuFile { .. } => {
                    paths::fetch(analysis, line, session, PathFilter::NuFiles)
                }
                // Module/overlay syntax is not implemented by this frontend.
                _ => Vec::new(),
            });
        }
        Some(Completion::Command(_)) => return ProviderOutcome::Answer(Vec::new()),
        None => {}
    }
    if metadata.reference.is_some() {
        return ProviderOutcome::Answer(Vec::new());
    }
    ProviderOutcome::Answer(shape_values(analysis, line, session, &metadata.shape))
}

fn shape_values(
    analysis: &CompletionAnalysis,
    line: &str,
    session: &CompletionSession,
    shape: &SyntaxShape,
) -> Vec<CompletionCandidate> {
    match shape {
        SyntaxShape::Directory => paths::fetch(analysis, line, session, PathFilter::Directories),
        SyntaxShape::Filepath
        | SyntaxShape::GlobPattern
        | SyntaxShape::ExternalArgument
        | SyntaxShape::String
        | SyntaxShape::Any => paths::fetch(analysis, line, session, PathFilter::Files),
        SyntaxShape::OneOf(shapes) => shapes
            .iter()
            .flat_map(|shape| shape_values(analysis, line, session, shape))
            .collect(),
        SyntaxShape::List(inner) => shape_values(analysis, line, session, inner),
        SyntaxShape::Boolean => ["true", "false"]
            .iter()
            .filter(|text| text.starts_with(&analysis.site.prefix))
            .map(|text| paths::value_candidate(analysis, line, text, CompletionKind::Value, true))
            .collect(),
        SyntaxShape::Keyword(keyword, _) => std::str::from_utf8(keyword)
            .ok()
            .filter(|text| text.starts_with(&analysis.site.prefix))
            .map(|text| {
                vec![paths::value_candidate(
                    analysis,
                    line,
                    text,
                    CompletionKind::Value,
                    true,
                )]
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}
