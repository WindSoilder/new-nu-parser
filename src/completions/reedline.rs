//! Optional terminal adapter. Syntax analysis remains in the editor-neutral core.
use super::{CompletionRequest, CompletionSession, analyze, complete_with_diagnostics};
use crate::errors::InputCompleteness;

/// Replace the snapshot between prompts after the host has committed execution.
pub struct ReedlineCompleter {
    session: CompletionSession,
    diagnostics: Vec<String>,
}

impl ReedlineCompleter {
    pub fn new(session: CompletionSession) -> Self {
        Self {
            session,
            diagnostics: Vec::new(),
        }
    }
    pub fn update(&mut self, session: CompletionSession) {
        self.session = session;
        self.diagnostics.clear();
    }
    pub fn session(&self) -> &CompletionSession {
        &self.session
    }
    pub fn diagnostics(&self) -> &[String] {
        &self.diagnostics
    }
}

impl ::reedline::Completer for ReedlineCompleter {
    fn complete(&mut self, line: &str, cursor: usize) -> ::reedline::CompletionResult {
        let response = complete_with_diagnostics(CompletionRequest { line, cursor }, &self.session);
        self.diagnostics = response.diagnostics;
        let suggestions = response
            .candidates
            .into_iter()
            .map(|candidate| ::reedline::Suggestion {
                value: candidate.replacement,
                description: candidate.description,
                span: ::reedline::Span::new(candidate.range.start, candidate.range.end),
                append_whitespace: candidate.append_whitespace && candidate.range.end == line.len(),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        ::reedline::CompletionResult::fresh(suggestions)
    }
}

/// Continue multiline editing only for structurally incomplete input. Invalid
/// input can be submitted for the host's normal strict diagnostics.
pub struct AstValidator;

impl ::reedline::Validator for AstValidator {
    fn validate(&self, line: &str) -> ::reedline::ValidationResult {
        match analyze(line, line.len()).completeness {
            InputCompleteness::Incomplete => ::reedline::ValidationResult::Incomplete,
            _ => ::reedline::ValidationResult::Complete,
        }
    }
}
