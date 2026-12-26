//! Filesystem providers consume an AST-owned word and a host-owned environment.
use super::{CompletionAnalysis, CompletionCandidate, CompletionKind, CompletionSession};
use crate::parser::AstNode;
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Copy)]
pub(crate) enum PathFilter {
    Files,
    Directories,
    NuFiles,
    Executables,
}

pub(crate) fn fetch(
    analysis: &CompletionAnalysis,
    line: &str,
    session: &CompletionSession,
    filter: PathFilter,
) -> Vec<CompletionCandidate> {
    let prefix = decoded_prefix(analysis);
    let split = prefix
        .rfind(std::path::is_separator)
        .map_or(0, |index| index + 1);
    let (parent, partial) = prefix.split_at(split);
    let (display_parent, base) = if prefix == "~" {
        ("~/".to_owned(), session.home.clone())
    } else if parent.starts_with("~/") || parent.starts_with("~\\") {
        (
            parent.to_owned(),
            session.home.as_ref().map(|home| home.join(&parent[2..])),
        )
    } else {
        let path = Path::new(parent);
        (
            parent.to_owned(),
            Some(if path.is_absolute() {
                path.to_owned()
            } else {
                session.cwd.join(path)
            }),
        )
    };
    let Some(base) = base else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let partial = if prefix == "~" { "" } else { partial };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !name.starts_with(partial)
            || (!session.show_hidden && name.starts_with('.') && !partial.starts_with('.'))
        {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = path.metadata() else {
            continue;
        };
        let directory = metadata.is_dir();
        if !directory
            && (matches!(filter, PathFilter::Directories)
                || (matches!(filter, PathFilter::NuFiles)
                    && path.extension().is_none_or(|ext| ext != "nu"))
                || (matches!(filter, PathFilter::Executables) && !executable(&path, &metadata)))
        {
            continue;
        }
        if !directory && !metadata.is_file() {
            continue;
        }
        let mut text = format!("{display_parent}{name}");
        if directory {
            text.push(std::path::MAIN_SEPARATOR);
        }
        candidates.push(value_candidate(
            analysis,
            line,
            &text,
            if directory {
                CompletionKind::Directory
            } else {
                CompletionKind::File
            },
            !directory,
        ));
    }
    candidates
}

pub(crate) fn executables(session: &CompletionSession) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for directory in &session.path {
        let directory = if directory.is_absolute() {
            directory.clone()
        } else {
            session.cwd.join(directory)
        };
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = path.metadata() else {
                continue;
            };
            if metadata.is_file()
                && executable(&path, &metadata)
                && let Some(name) = entry.file_name().to_str()
            {
                names.insert(name.to_owned());
            }
        }
    }
    names
}

fn executable(_path: &Path, metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        _path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                ["exe", "com", "bat", "cmd"]
                    .iter()
                    .any(|ext| extension.eq_ignore_ascii_case(ext))
            })
    }
    #[cfg(not(any(unix, windows)))]
    {
        metadata.is_file()
    }
}

pub(crate) fn decoded_prefix(analysis: &CompletionAnalysis) -> String {
    let prefix = &analysis.site.prefix;
    let Some(node) = analysis.site.node else {
        return prefix.clone();
    };
    let source = analysis.compiler.get_span_contents(node);
    if source.first() == Some(&b'"') && matches!(analysis.compiler.get_node(node), AstNode::String)
    {
        let quoted = format!("\"{prefix}\"");
        crate::ir_generator::literal::string(&quoted).unwrap_or_else(|_| prefix.clone())
    } else {
        prefix.clone()
    }
}

/// Quote according to the AST-owned word. Source text is inspected only after
/// ownership is established; no tokenization or syntax routing happens here.
pub(crate) fn value_candidate(
    analysis: &CompletionAnalysis,
    _line: &str,
    value: &str,
    kind: CompletionKind,
    append: bool,
) -> CompletionCandidate {
    let mut range = analysis.site.replacement.clone();
    let mut replacement = value.to_owned();
    let mut quoted = false;
    if let Some(node) = analysis.site.node
        && matches!(
            analysis.compiler.get_node(node),
            AstNode::String | AstNode::RawString
        )
    {
        let span = analysis.compiler.get_span(node);
        let source = analysis.compiler.get_span_contents(node);
        let quote = source
            .first()
            .copied()
            .filter(|quote| matches!(quote, b'\'' | b'"' | b'`'));
        if let Some(quote) = quote {
            quoted = true;
            if quote != b'"' && value.as_bytes().contains(&quote) {
                range = span.start.saturating_sub(analysis.buffer_span.start)
                    ..span.end.saturating_sub(analysis.buffer_span.start);
                replacement = double_quoted(value);
            } else {
                replacement = if quote == b'"' {
                    double_contents(value)
                } else {
                    value.to_owned()
                };
                let closed = source.len() > 1 && source.last() == Some(&quote);
                if !closed && append {
                    replacement.push(quote as char);
                }
            }
        } else if matches!(analysis.compiler.get_node(node), AstNode::RawString)
            && let Some(open) = source.iter().position(|&byte| byte == b'\'')
        {
            quoted = true;
            let closing = format!("'{}", "#".repeat(open.saturating_sub(1)));
            if value.contains(&closing) {
                range = span.start.saturating_sub(analysis.buffer_span.start)
                    ..span.end.saturating_sub(analysis.buffer_span.start);
                replacement = double_quoted(value);
            } else if append && !source.ends_with(closing.as_bytes()) {
                replacement.push_str(&closing);
            }
        }
    }
    if !quoted && needs_quotes(value) {
        replacement = double_quoted(value);
    }
    CompletionCandidate {
        replacement,
        range,
        kind,
        description: None,
        append_whitespace: append && !quoted,
    }
}

pub(crate) fn needs_quotes(value: &str) -> bool {
    value.is_empty()
        || value.starts_with('-')
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || !(ch.is_alphanumeric() || "_-./\\~:".contains(ch)))
}

fn double_contents(value: &str) -> String {
    let mut text = String::new();
    for ch in value.chars() {
        match ch {
            '\\' => text.push_str("\\\\"),
            '"' => text.push_str("\\\""),
            '\n' => text.push_str("\\n"),
            '\r' => text.push_str("\\r"),
            '\t' => text.push_str("\\t"),
            ch if ch.is_control() => text.push_str(&format!("\\u{{{:x}}}", ch as u32)),
            _ => text.push(ch),
        }
    }
    text
}
pub(crate) fn double_quoted(value: &str) -> String {
    format!("\"{}\"", double_contents(value))
}
