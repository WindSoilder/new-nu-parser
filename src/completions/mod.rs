//! Editor-independent completion analysis over this parser's own flat AST.
//!
//! Analysis owns disposable compiler state. It does not resolve, compile, or
//! execute the editing buffer and does not publish definitions to an engine.

mod custom;
mod dynamic;
mod members;
mod metadata;
mod modules;
mod paths;
mod providers;
#[cfg(feature = "reedline")]
pub mod reedline;
mod scope;
mod session;
mod site;
pub(crate) use site::children as ast_children;

pub use providers::{
    complete, complete_analysis, complete_with_compiler, complete_with_diagnostics,
};
pub use session::{CommandMetadata, CompletionReference, CompletionSession, SessionVariable};
pub use site::{CompletionSite, SiteKind, resolve_site};

use crate::{
    compiler::{Compiler, Span, Spanned},
    errors::InputCompleteness,
    lexer::{LexError, lex_for_editing},
    parser::Parser,
};
use std::ops::Range;

/// A complete editor buffer and its byte cursor.
#[derive(Debug, Clone, Copy)]
pub struct CompletionRequest<'a> {
    pub line: &'a str,
    pub cursor: usize,
}

/// The semantic category used to display a suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Command,
    Flag,
    Variable,
    File,
    Directory,
    Member,
    Value,
}

/// An exact buffer-relative edit, independent of a terminal editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionCandidate {
    pub replacement: String,
    pub range: Range<usize>,
    pub kind: CompletionKind,
    pub description: Option<String>,
    /// Append a space only at end of buffer, never inside a preserved delimiter.
    pub append_whitespace: bool,
}

impl CompletionCandidate {
    /// Apply a valid edit while leaving all surrounding text intact.
    pub fn apply(&self, line: &str) -> Option<String> {
        let before = line.get(..self.range.start)?;
        let after = line.get(self.range.end..)?;
        if self.range.start > self.range.end {
            return None;
        }
        let mut result =
            String::with_capacity(before.len() + self.replacement.len() + after.len() + 1);
        result.push_str(before);
        result.push_str(&self.replacement);
        if self.append_whitespace && after.is_empty() {
            result.push(' ');
        }
        result.push_str(after);
        Some(result)
    }
}

/// An empty answer is still authoritative; only declining permits fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderOutcome {
    Answer(Vec<CompletionCandidate>),
    Contribute(Vec<CompletionCandidate>),
    Decline,
}

/// Suggestions plus nonfatal custom-completer failures for the host to display.
#[derive(Debug, Default)]
pub struct CompletionResponse {
    pub candidates: Vec<CompletionCandidate>,
    pub diagnostics: Vec<String>,
}

/// Recovered syntax and cursor context for one disposable editing buffer.
pub struct CompletionAnalysis {
    pub compiler: Compiler,
    pub site: CompletionSite,
    pub completeness: InputCompleteness,
    pub lexical_errors: Vec<Spanned<LexError>>,
    /// Compiler-global source extent of this request, before any edit conversion.
    pub buffer_span: Span,
    /// A clamped UTF-8 byte boundary relative to the editing buffer.
    pub cursor: usize,
}

/// Analyze a buffer with the parser's default command metadata.
pub fn analyze(line: &str, cursor: usize) -> CompletionAnalysis {
    analyze_with_compiler(Compiler::new(), line, cursor)
}

/// Analyze with caller-owned metadata copied into a disposable compiler.
///
/// Existing arenas and sources can precede the editing buffer. Returned edit
/// ranges always refer to `line`, while node IDs refer to the returned compiler.
pub fn analyze_with_compiler(
    mut compiler: Compiler,
    line: &str,
    cursor: usize,
) -> CompletionAnalysis {
    let cursor = normalize_cursor(line, cursor);
    let offset = compiler.span_offset();
    compiler.add_file("<completion>", line.as_bytes());
    let buffer_span = Span::new(offset, offset + line.len());
    let (tokens, lexical_errors, lexical_status) = lex_for_editing(line.as_bytes(), offset);
    let (mut compiler, parser_status) = Parser::new(compiler, tokens).parse_for_editing();
    // Leading whitespace is not tokenized, but belongs to this root's query range.
    if let Some(root) = compiler.root {
        compiler.spans[root.get()] = buffer_span;
    }
    let site = resolve_site(&compiler, buffer_span, line, cursor);
    CompletionAnalysis {
        compiler,
        site,
        completeness: lexical_status.combine(parser_status),
        lexical_errors,
        buffer_span,
        cursor,
    }
}

pub(crate) fn normalize_cursor(line: &str, cursor: usize) -> usize {
    let mut cursor = cursor.min(line.len());
    while !line.is_char_boundary(cursor) {
        cursor -= 1;
    }
    cursor
}

mod overlays;
