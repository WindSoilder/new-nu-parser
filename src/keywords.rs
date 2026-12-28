//! Local language inventory. Parser functions, rather than command signatures,
//! own the grammar of these forms.

pub const UPSTREAM_KEYWORDS: &[&str] = &[
    "alias",
    "break",
    "collect",
    "const",
    "continue",
    "def",
    "export",
    "export alias",
    "export const",
    "export def",
    "export extern",
    "export module",
    "export type",
    "export use",
    "export-env",
    "extern",
    "for",
    "hide",
    "if",
    "let",
    "loop",
    "match",
    "module",
    "mut",
    "overlay",
    "overlay hide",
    "overlay new",
    "overlay use",
    "plugin use",
    "return",
    "run",
    "source",
    "source-env",
    "try",
    "type",
    "use",
    "where",
    "while",
];

/// Implemented single-word grammar forms. `exit` and unary `not` are outside
/// the upstream keyword-command count. `plugin use` remains shadowable by a local
/// multiword command for compatibility with the existing frontend.
pub const DIRECT_FORMS: &[&str] = &[
    "alias",
    "break",
    "collect",
    "const",
    "continue",
    "def",
    "exit",
    "export",
    "export-env",
    "extern",
    "for",
    "hide",
    "if",
    "let",
    "loop",
    "match",
    "mut",
    "module",
    "not",
    "overlay",
    "return",
    "run",
    "source",
    "source-env",
    "try",
    "type",
    "use",
    "where",
    "while",
];

pub fn reserved_command_name(name: &[u8]) -> bool {
    let word = name
        .split(|byte| byte.is_ascii_whitespace())
        .next()
        .unwrap_or_default();
    DIRECT_FORMS
        .iter()
        .any(|keyword| keyword.as_bytes() == word)
}
