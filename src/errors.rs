use crate::id::NodeId;

/// Whether editing input can be submitted, needs more input, or contains an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputCompleteness {
    #[default]
    Complete,
    Incomplete,
    Invalid,
}

impl InputCompleteness {
    /// Combine independent lexical and grammatical observations.
    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Invalid, _) | (_, Self::Invalid) => Self::Invalid,
            (Self::Incomplete, _) | (_, Self::Incomplete) => Self::Incomplete,
            _ => Self::Complete,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Severity {
    Error,
    Note,
}

#[derive(Debug, Clone)]
pub struct SourceError {
    pub message: String,
    pub node_id: NodeId,
    pub severity: Severity,
}
