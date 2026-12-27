use crate::compiler::{Span, Spanned};
use crate::errors::InputCompleteness;
use logos::{Lexer, Logos};

#[derive(Debug, Default, Copy, Clone, PartialEq)]
pub enum LexError {
    #[default]
    Generic,
    UnmatchedStrInterpLParen,
    UnmatchedStrInterpRParen,
    UnmatchedRawStringRSharp,
    UnterminatedString,
    UnclosedDelimiter,
    UnexpectedDelimiter,
}

/// Average number of bytes per token used for estimating the tokens buffer size.
///
/// Estimated with this snippet:
/// let res = ls tests/**/*.nu | get name | each {|name|
///     let nbytes = open --raw $name | into binary | length
///     let ntokens = cargo run -- $name | lines | where $it starts-with 'Token3' | length
///     {
///         file: $name
///         nbytes: $nbytes
///         ntokens: $ntokens
///         bytes_per_token: ($nbytes / $ntokens)
///     }
/// }
///
/// TODO: Use larger and more representative codebase to estimate this
const AVG_BYTES_PER_TOKEN: usize = 2;

/// Lexed tokens
///
/// Tokens and spans are stored in separate vectors indexed by a position index (starting at 0).
#[derive(Clone)]
pub struct Tokens {
    pos: usize,
    tokens: Vec<Token>,
    spans: Vec<Span>,
}

impl Tokens {
    /// Create a new Tokens with allocated storage for the tokens and spans
    pub fn new(source: &[u8]) -> Self {
        let estimated_num_tokens = source.len() / AVG_BYTES_PER_TOKEN;
        Tokens {
            pos: 0,
            tokens: Vec::with_capacity(estimated_num_tokens),
            spans: Vec::with_capacity(estimated_num_tokens),
        }
    }

    // Position-related methods

    /// Advance position to point at the next token
    ///
    /// Note that this can potentially point beyond the tokens if called enough times. The parser
    /// should correctly check for EOF and terminate without advancing further.
    pub fn advance(&mut self) {
        debug_assert!(self.pos < self.tokens.len());
        self.pos += 1;
    }

    /// Return current position
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Set current position
    pub fn set_pos(&mut self, pos: usize) {
        self.pos = pos;
    }

    // Adding and fetching tokens

    /// Push a spanned token to the internal storage
    pub fn push(&mut self, token: Token, span: Span) {
        self.tokens.push(token);
        self.spans.push(span);
    }

    /// Check the token at the current position
    pub fn peek(&self) -> (Token, Span) {
        (self.peek_token(), self.peek_span())
    }

    /// Same as peek() but return only the token
    pub fn peek_token(&self) -> Token {
        self.tokens[self.pos]
    }

    /// Same as peek() but return only the span
    pub fn peek_span(&self) -> Span {
        self.spans[self.pos]
    }

    pub(crate) fn peek_ahead(&self, offset: usize) -> Option<(Token, Span)> {
        let index = self.pos.checked_add(offset)?;
        Some((*self.tokens.get(index)?, *self.spans.get(index)?))
    }

    pub(crate) fn comment_spans(&self) -> Vec<Span> {
        self.tokens
            .iter()
            .zip(&self.spans)
            .filter_map(|(token, span)| (*token == Token::Comment).then_some(*span))
            .collect()
    }

    pub(crate) fn previous(&self) -> Option<(Token, Span)> {
        let pos = self.pos.checked_sub(1)?;
        Some((*self.tokens.get(pos)?, *self.spans.get(pos)?))
    }

    // Printing

    /// Format the tokens into a human-readable output for debugging
    pub fn display(&self, source: &[u8]) -> String {
        let mut result = String::new();

        result.push_str("==== TOKENS ====\n");

        for (i, (token, span)) in self.tokens.iter().zip(self.spans.iter()).enumerate() {
            result.push_str(&format!(
                "Token3 {i:4}: {:25} span: {:4} .. {:4} '{}'\n",
                format!("{:?}", token),
                span.start,
                span.end,
                String::from_utf8_lossy(
                    source
                        .get(span.start..span.end)
                        .expect("missing source of token span")
                )
                .replace("\r", "\\r")
                .replace("\n", "\\n")
                .replace("\t", "\\t")
            ));
        }

        result
    }

    /// Print the output of display() to standard output
    pub fn print(&self, source: &[u8]) {
        let output = self.display(source);
        print!("{output}");
    }

    /// Print the output of display() to standard error
    pub fn eprint(&self, source: &[u8]) {
        let output = self.display(source);
        eprint!("{output}");
    }
}

// TODO: Deduplicate code between lex_internal_dq_string_interp() and lex_internal_sq_string_interp()
/// Lex the contents of a double-quoted string interpolation
fn lex_internal_dq_string_interp(
    contents: &[u8],
    span_offset: usize,
    tokens: &mut Tokens,
) -> Result<(), Spanned<LexError>> {
    let lexer = DqStrInterpToken::lexer(contents).spanned();

    for (res, span) in lexer {
        let new_span = Span::new(span.start + span_offset, span.end + span_offset);
        match res {
            Ok(DqStrInterpToken::Start) => {
                tokens.push(Token::DqStringInterpStart, new_span);
            }
            Ok(DqStrInterpToken::StringChunk) => {
                tokens.push(Token::StrInterpChunk, new_span);
            }
            Ok(DqStrInterpToken::Subexpression) => {
                tokens.push(
                    Token::StrInterpLParen,
                    Span::new(new_span.start, new_span.start + 1),
                );

                lex_internal(
                    &contents[span.start + 1..span.end - 1],
                    span_offset + span.start + 1,
                    tokens,
                )?;

                tokens.push(
                    Token::StrInterpRParen,
                    Span::new(new_span.end - 1, new_span.end),
                );
            }
            Ok(DqStrInterpToken::End) => {
                tokens.push(Token::DqStrInterpEnd, new_span);
                return Ok(());
            }
            Err(e) => {
                return Err(Spanned::new(e, new_span));
            }
        }
    }

    Ok(())
}

// TODO: Deduplicate code between lex_internal_dq_string_interp() and lex_internal_sq_string_interp()
/// Lex the contents of a single-quoted string interpolation
fn lex_internal_sq_string_interp(
    contents: &[u8],
    span_offset: usize,
    tokens: &mut Tokens,
) -> Result<(), Spanned<LexError>> {
    let lexer = SqStrInterpToken::lexer(contents).spanned();

    for (res, span) in lexer {
        let new_span = Span::new(span.start + span_offset, span.end + span_offset);
        match res {
            Ok(SqStrInterpToken::Start) => {
                tokens.push(Token::SqStringInterpStart, new_span);
            }
            Ok(SqStrInterpToken::StringChunk) => {
                tokens.push(Token::StrInterpChunk, new_span);
            }
            Ok(SqStrInterpToken::Subexpression) => {
                tokens.push(
                    Token::StrInterpLParen,
                    Span::new(new_span.start, new_span.start + 1),
                );

                lex_internal(
                    &contents[span.start + 1..span.end - 1],
                    span_offset + span.start + 1,
                    tokens,
                )?;

                tokens.push(
                    Token::StrInterpRParen,
                    Span::new(new_span.end - 1, new_span.end),
                );
            }
            Ok(SqStrInterpToken::End) => {
                tokens.push(Token::SqStrInterpEnd, new_span);
                return Ok(());
            }
            Err(e) => {
                return Err(Spanned::new(e, new_span));
            }
        }
    }

    Ok(())
}

fn lex_internal(
    contents: &[u8],
    span_offset: usize,
    tokens: &mut Tokens,
) -> Result<(), Spanned<LexError>> {
    let mut lexer = Token::lexer(contents);

    while let Some(res) = lexer.next() {
        let span = lexer.span();
        let new_span = Span::new(span.start + span_offset, span.end + span_offset);
        // Keep trailing-dot floats (`2.`), but disambiguate the first
        // dot of `1..3` before the float rule can swallow it.
        if matches!(res, Ok(Token::Float))
            && contents[span.clone()].ends_with(b".")
            && lexer.remainder().starts_with(b".")
        {
            tokens.push(Token::Int, Span::new(new_span.start, new_span.end - 1));
            let extra = if lexer.remainder().starts_with(b"..") {
                2
            } else {
                1
            };
            tokens.push(
                if extra == 2 {
                    Token::DotDotDot
                } else {
                    Token::DotDot
                },
                Span::new(new_span.end - 1, new_span.end + extra),
            );
            lexer.bump(extra);
            continue;
        }
        match res {
            Ok(Token::DqStrInterp) => lex_internal_dq_string_interp(
                &contents[span.start..span.end],
                span_offset + span.start,
                tokens,
            )?,
            Ok(Token::SqStrInterp) => lex_internal_sq_string_interp(
                &contents[span.start..span.end],
                span_offset + span.start,
                tokens,
            )?,
            Ok(token) => tokens.push(token, new_span),
            Err(e) => {
                return Err(Spanned::new(e, new_span));
            }
        }
    }

    Ok(())
}

/// Lex the source contents and return allocated Tokens.
///
/// In the case of error, you can look up the last stored token to get a clue what went wrong. The
/// last stored token is always End Of File (EOF), so there will always be at least one token.
pub fn lex(contents: &[u8], span_offset: usize) -> (Tokens, Result<(), Spanned<LexError>>) {
    // TODO: We might require the contents to always end with a newline, in which case return an error
    let mut tokens = Tokens::new(contents);
    let res = lex_internal(contents, span_offset, &mut tokens);

    tokens.push(
        Token::Eof,
        Span::new(contents.len() + span_offset, contents.len() + span_offset),
    );

    if let Err(e) = res {
        return (tokens, Err(e));
    }

    (tokens, Ok(()))
}

/// Lex editing input without dropping the remainder after the first error.
///
/// Unterminated strings retain their original extent. Interpolated expressions
/// are lexed recursively, so an unfinished expression is still available to the
/// local parser. No synthetic bytes are appended to the source.
pub fn lex_for_editing(
    contents: &[u8],
    span_offset: usize,
) -> (Tokens, Vec<Spanned<LexError>>, InputCompleteness) {
    let mut tokens = Tokens::new(contents);
    let mut errors = Vec::new();
    let mut status = InputCompleteness::Complete;
    lex_editing_inner(contents, span_offset, &mut tokens, &mut errors, &mut status);

    let mut delimiters = Vec::new();
    for (&token, &span) in tokens.tokens.iter().zip(&tokens.spans) {
        match token {
            Token::LParen | Token::LSquare | Token::LCurly | Token::StrInterpLParen => {
                delimiters.push((token, span));
            }
            Token::RParen | Token::RSquare | Token::RCurly | Token::StrInterpRParen => {
                let expected = match token {
                    Token::RParen => Token::LParen,
                    Token::RSquare => Token::LSquare,
                    Token::RCurly => Token::LCurly,
                    _ => Token::StrInterpLParen,
                };
                if delimiters.last().is_some_and(|&(open, _)| open == expected) {
                    delimiters.pop();
                } else {
                    errors.push(Spanned::new(LexError::UnexpectedDelimiter, span));
                    status = InputCompleteness::Invalid;
                }
            }
            _ => {}
        }
    }
    for (_, span) in delimiters {
        errors.push(Spanned::new(LexError::UnclosedDelimiter, span));
        status = status.combine(InputCompleteness::Incomplete);
    }
    let end = contents.len() + span_offset;
    tokens.push(Token::Eof, Span::new(end, end));
    (tokens, errors, status)
}

fn lex_editing_inner(
    contents: &[u8],
    offset: usize,
    tokens: &mut Tokens,
    errors: &mut Vec<Spanned<LexError>>,
    status: &mut InputCompleteness,
) {
    let mut pos = 0;
    while pos < contents.len() {
        if matches!(contents[pos], b' ' | b'\t') {
            pos += 1;
            continue;
        }
        if contents[pos..].starts_with(b"$\"") || contents[pos..].starts_with(b"$'") {
            pos +=
                lex_editing_interpolation(&contents[pos..], offset + pos, tokens, errors, status);
            continue;
        }
        let mut lexer = Token::lexer(&contents[pos..]);
        let Some(result) = lexer.next() else { break };
        let local = lexer.span();
        let start = pos + local.start;
        let mut end = pos + local.end;
        let span = Span::new(offset + start, offset + end);
        match result {
            Ok(Token::Float)
                if contents[start..end].ends_with(b".") && contents.get(end) == Some(&b'.') =>
            {
                tokens.push(Token::Int, Span::new(span.start, span.end - 1));
                let extra = if contents.get(end + 1) == Some(&b'.') {
                    2
                } else {
                    1
                };
                tokens.push(
                    if extra == 2 {
                        Token::DotDotDot
                    } else {
                        Token::DotDot
                    },
                    Span::new(span.end - 1, span.end + extra),
                );
                end += extra;
            }
            Ok(token) => tokens.push(token, span),
            Err(error) => {
                let recovered = match contents.get(start) {
                    Some(b'"') => Some(Token::DoubleQuotedString),
                    Some(b'\'') => Some(Token::SingleQuotedString),
                    Some(b'`') => Some(Token::BacktickBareword),
                    _ if error == LexError::UnmatchedRawStringRSharp => Some(Token::RawString),
                    _ => None,
                };
                if let Some(token) = recovered {
                    end = contents.len();
                    let span = Span::new(offset + start, offset + end);
                    tokens.push(token, span);
                    errors.push(Spanned::new(LexError::UnterminatedString, span));
                    *status = status.combine(InputCompleteness::Incomplete);
                } else {
                    tokens.push(Token::Invalid, span);
                    errors.push(Spanned::new(error, span));
                    *status = InputCompleteness::Invalid;
                }
            }
        }
        pos = end;
    }
}

fn lex_editing_interpolation(
    contents: &[u8],
    offset: usize,
    tokens: &mut Tokens,
    errors: &mut Vec<Spanned<LexError>>,
    status: &mut InputCompleteness,
) -> usize {
    let quote = contents[1];
    tokens.push(
        if quote == b'"' {
            Token::DqStringInterpStart
        } else {
            Token::SqStringInterpStart
        },
        Span::new(offset, offset + 2),
    );
    let mut pos = 2;
    let mut chunk = pos;
    while pos < contents.len() {
        if quote == b'"' && contents[pos] == b'\\' {
            pos = (pos + 2).min(contents.len());
        } else if contents[pos] == quote {
            if chunk < pos {
                tokens.push(
                    Token::StrInterpChunk,
                    Span::new(offset + chunk, offset + pos),
                );
            }
            tokens.push(
                if quote == b'"' {
                    Token::DqStrInterpEnd
                } else {
                    Token::SqStrInterpEnd
                },
                Span::new(offset + pos, offset + pos + 1),
            );
            return pos + 1;
        } else if contents[pos] == b'(' {
            if chunk < pos {
                tokens.push(
                    Token::StrInterpChunk,
                    Span::new(offset + chunk, offset + pos),
                );
            }
            tokens.push(
                Token::StrInterpLParen,
                Span::new(offset + pos, offset + pos + 1),
            );
            let start = pos + 1;
            let mut end = contents.len();
            let mut depth = 1;
            // Reuse lexical ownership: ')' inside a comment, quoted string,
            // raw string, or nested interpolation is not a closing delimiter.
            let mut inner = Token::lexer(&contents[start..]);
            while let Some(token) = inner.next() {
                match token {
                    Ok(Token::LParen) => depth += 1,
                    Ok(Token::RParen) => {
                        depth -= 1;
                        if depth == 0 {
                            end = start + inner.span().start;
                            break;
                        }
                    }
                    Err(LexError::UnmatchedRawStringRSharp) => break,
                    _ => {}
                }
            }
            lex_editing_inner(
                &contents[start..end],
                offset + start,
                tokens,
                errors,
                status,
            );
            if depth != 0 {
                errors.push(Spanned::new(
                    LexError::UnmatchedStrInterpLParen,
                    Span::new(offset + pos, offset + end),
                ));
                *status = status.combine(InputCompleteness::Incomplete);
                return contents.len();
            }
            tokens.push(
                Token::StrInterpRParen,
                Span::new(offset + end, offset + end + 1),
            );
            pos = end + 1;
            chunk = pos;
        } else {
            pos += 1;
        }
    }
    if chunk < pos {
        tokens.push(
            Token::StrInterpChunk,
            Span::new(offset + chunk, offset + pos),
        );
    }
    errors.push(Spanned::new(
        LexError::UnterminatedString,
        Span::new(offset, offset + pos),
    ));
    *status = status.combine(InputCompleteness::Incomplete);
    pos
}

fn match_rawstring(remainder: &[u8], lexer: &mut Lexer<Token>) -> Result<(), LexError> {
    let prefix = lexer.slice();
    let prefix_sharp_length = prefix[1..prefix.len() - 1].len(); // without first `r` and last `'`
    let mut pos = 0;

    while pos < remainder.len() {
        if remainder[pos] == b'\'' {
            // might be ending of raw string like '##, move forward and check.
            pos += 1;
            let mut postfix_sharp_length = 0;
            while pos < remainder.len() && remainder[pos] == b'#' {
                pos += 1;
                postfix_sharp_length += 1;
                if postfix_sharp_length == prefix_sharp_length {
                    // found a matched raw string.
                    lexer.bump(pos);
                    return Ok(());
                }
            }
        } else {
            pos += 1;
        }
    }
    Err(LexError::UnmatchedRawStringRSharp)
}

#[derive(Logos, Debug, Clone, Copy, PartialEq)]
#[logos(skip r"[ \t]+")]
#[logos(utf8 = false, error = LexError)]
pub enum Token {
    #[token("0x[")]
    BinaryPrefix,
    #[regex("0x[0-9a-fA-F][0-9a-fA-F_]*|(0[ob])?[0-9][0-9_]*", priority = 10)]
    Int,
    #[regex(r"([0-9][0-9_]*)*\.([0-9][0-9_]*)*([eE][+-]?[0-9_]+)?")]
    #[regex(r"[0-9][0-9_]*[eE][+-]?[0-9_]+", priority = 10)]
    Float,
    #[regex("\n|\r\n|\x0C")]
    Newline,
    #[regex(r#""([^"\\]|\\.)*""#)]
    DoubleQuotedString,
    #[regex(r#"'[^']*'"#)]
    SingleQuotedString,
    #[regex(r#"`[^`]*`"#)]
    BacktickBareword,
    #[regex("r#+'", |lex| match_rawstring(lex.remainder(), lex))]
    RawString,
    // #[regex(r#"[ \t]+"#)]
    // HorizontalWhitespace,
    #[regex(r#"[0-9]{4}-[0-9]{2}-[0-9]{2}(T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?)?(Z|[\+-][0-9]{2}:[0-9]{2})?"#)]
    Datetime,
    #[regex(r#"#[^\n]*"#, priority = 20, allow_greedy = true)]
    Comment,
    // lower priority to avoid clashing with Int
    #[regex(r#"(_|[^\s[:punct:]])(#|_|[^\s[:punct:]])*"#, priority = 2)]
    Bareword,
    #[token("...")]
    DotDotDot,
    #[token("..")]
    DotDot,
    #[token(".", priority = 10)] // higher priority to avoid "." being tokenized as Float
    Dot,
    #[token("(")]
    LParen,
    #[token(")")]
    RParen,
    #[token("[")]
    LSquare,
    #[token("]")]
    RSquare,
    #[token("{")]
    LCurly,
    #[token("}")]
    RCurly,
    #[token("<=")]
    LessThanEqual,
    #[token("<")]
    LessThan,
    #[token(">=")]
    GreaterThanEqual,
    #[token(">")]
    GreaterThan,
    #[token("++=")]
    PlusPlusEquals,
    #[token("++")]
    PlusPlus,
    #[token("+=")]
    PlusEquals,
    #[token("+")]
    Plus,
    #[token("->")]
    ThinArrow,
    #[token("=>")]
    ThickArrow,
    #[token("-=")]
    DashEquals,
    #[token("-")]
    Dash,
    #[token("--")]
    DashDash,
    #[token("**")]
    AsteriskAsterisk,
    #[token("*=")]
    AsteriskEquals,
    #[token("*")]
    Asterisk,
    #[token("//")]
    ForwardSlashForwardSlash,
    #[token("/=")]
    ForwardSlashEquals,
    #[token("/")]
    ForwardSlash,
    #[token("==")]
    EqualsEquals,
    #[token("=~")]
    EqualsTilde,
    #[token("=")]
    Equals,
    #[token("::")]
    ColonColon,
    #[token(":")]
    Colon,
    #[token("$")]
    Dollar,
    #[token(";")]
    Semicolon,
    #[token("!=")]
    ExclamationEquals,
    #[token("!~")]
    ExclamationTilde,
    #[token("!")]
    Exclamation,
    #[token("&&")]
    AmpersandAmpersand,
    #[token("&")]
    Ampersand,
    #[token(",")]
    Comma,
    #[token("?")]
    QuestionMark,
    #[token("^")]
    Caret,
    #[token("%")]
    Percent,
    #[token("@")]
    At,
    #[token("||")]
    PipePipe,
    #[token("|")]
    Pipe,
    #[token("o>")]
    OutGreaterThan,
    #[token("o>>")]
    OutGreaterGreaterThan,
    #[token("e>")]
    ErrGreaterThan,
    #[token("e>>")]
    ErrGreaterGreaterThan,
    #[token("o+e>")]
    OutErrGreaterThan,
    #[token("o+e>>")]
    OutErrGreaterGreaterThan,
    #[token("e>|")]
    ErrGreaterThanPipe,
    #[token("o+e>|")]
    OutErrGreaterThanPipe,
    /// Double quoted string interpolation $"..."
    ///
    /// The token is passed to a separate lexer and is not actually present in the result.
    /// A callback owns delimiters so quotes inside subexpressions are independent.
    #[token(r#"$""#, match_interpolation)]
    DqStrInterp,
    /// Single-quoted string interpolation $'...'
    ///
    /// The token is passed to a separate lexer and is not actually present in the result.
    #[token("$'", match_interpolation)]
    SqStrInterp,
    /// Start of double-quoted string interpoloation $" (returned from separate lexing)
    DqStringInterpStart,
    /// Start of single-quoted string interpoloation $' (returned from separate lexing)
    SqStringInterpStart,
    /// Non-interpolated string chunk within any string interpolation (returned from separate lexing)
    ///
    /// For example, "foo" within $"foo(1)"
    StrInterpChunk,
    /// Left parenthesis inside any string interpolation (returned from separate lexing)
    StrInterpLParen,
    /// Right parenthesis inside any string interpolation (returned from separate lexing)
    StrInterpRParen,
    /// End of double string interpolation (returned from separate lexing)
    DqStrInterpEnd,
    /// End of simple string interpolation (returned from separate lexing)
    SqStrInterpEnd,
    /// End of file, doesn't match any syntax, but lexed tokens always end with it
    Eof,
    /// An invalid lexeme retained only by editing lexing.
    Invalid,
}

fn subexpression_end(remainder: &[u8]) -> Result<usize, LexError> {
    let mut depth = 1;
    // Let the normal lexer own strings, comments, raw strings and nested
    // interpolation. Their parentheses do not delimit this expression.
    let mut lexer = Token::lexer(remainder);
    while let Some(token) = lexer.next() {
        match token {
            Ok(Token::LParen) => depth += 1,
            Ok(Token::RParen) => {
                depth -= 1;
                if depth == 0 {
                    return Ok(lexer.span().end);
                }
            }
            Err(_) => return Err(LexError::UnmatchedStrInterpLParen),
            _ => {}
        }
    }
    Err(LexError::UnmatchedStrInterpLParen)
}

fn match_interpolation(lexer: &mut Lexer<Token>) -> Result<(), LexError> {
    let quote = lexer.slice()[1];
    let remainder = lexer.remainder();
    let mut pos = 0;
    while pos < remainder.len() {
        match remainder[pos] {
            b'\\' if quote == b'"' => pos = (pos + 2).min(remainder.len()),
            ch if ch == quote => {
                lexer.bump(pos + 1);
                return Ok(());
            }
            b'(' => pos += 1 + subexpression_end(&remainder[pos + 1..])?,
            _ => pos += 1,
        }
    }
    Err(LexError::UnterminatedString)
}

fn match_subexpression<'a, T: Logos<'a>>(
    remainder: &[u8],
    lexer: &mut Lexer<'a, T>,
) -> Result<(), LexError> {
    lexer.bump(subexpression_end(remainder)?);
    Ok(())
}

/// Tokens representing double-quoted string interpolation
#[derive(Logos, Debug, Clone, Copy, PartialEq)]
#[logos(utf8 = false, error = LexError)]
enum DqStrInterpToken {
    #[token(r#"$""#)]
    Start,
    #[regex(r#"([^"\\\(]|\\.)+"#)]
    StringChunk,
    #[token("(", |lex| match_subexpression(lex.remainder(), lex))]
    Subexpression,
    #[token(r#"""#)]
    End,
}

/// Tokens representing single-quoted string interpolation
#[derive(Logos, Debug, Clone, Copy, PartialEq)]
#[logos(utf8 = false, error = LexError)]
enum SqStrInterpToken {
    #[token(r#"$'"#)]
    Start,
    #[regex(r#"[^'\(]+"#)]
    StringChunk,
    #[token("(", |lex| match_subexpression(lex.remainder(), lex))]
    Subexpression,
    #[token(r#"'"#)]
    End,
}

#[cfg(test)]
mod test {
    /// Lexer tests useful for smaller sources, errors and corner cases
    use crate::compiler::{Span, Spanned};
    use crate::lexer::{Token, lex};

    use super::LexError;

    fn test_lex(
        src: &[u8],
        expected_tokens: &[(Token, Span)],
        expected_result: Result<(), Spanned<LexError>>,
    ) {
        let (mut actual_tokens, actual_result) = lex(src, 0);

        assert_eq!(expected_result, actual_result, "Lexing result mismatch");

        for (i, expected) in expected_tokens.iter().enumerate() {
            let actual = actual_tokens.peek();
            assert_eq!(expected, &actual, "Mismatch in token {}", i);
            actual_tokens.advance();
        }
    }

    fn span(start: usize, end: usize) -> Span {
        Span { start, end }
    }

    #[test]
    fn lex_last_eof() {
        test_lex(b"", &[(Token::Eof, span(0, 0))], Ok(()));
    }

    #[test]
    fn lex_unmatched_string() {
        // TODO: Make unmatched delimiters nicer
        test_lex(
            b"'unmatched string",
            &[(Token::Eof, span(17, 17))],
            Err(Spanned::new(LexError::Generic, Span::new(0, 17))),
        );
    }

    #[test]
    fn lex_string_interp_errors() {
        for source in [br#"$"foo(1""#.as_slice(), br#"$'foo(1'"#.as_slice()] {
            let (tokens, result) = lex(source, 0);
            assert_eq!(
                result.expect_err("unclosed interpolation expression").item,
                LexError::UnmatchedStrInterpLParen,
            );
            assert_eq!(tokens.tokens.last(), Some(&Token::Eof));
        }
    }

    #[test]
    fn interpolation_owns_nested_quotes_and_expression_spans() {
        test_lex(
            br#"$"foo("baz")bar""#,
            &[
                (Token::DqStringInterpStart, span(0, 2)),
                (Token::StrInterpChunk, span(2, 5)),
                (Token::StrInterpLParen, span(5, 6)),
                (Token::DoubleQuotedString, span(6, 11)),
                (Token::StrInterpRParen, span(11, 12)),
                (Token::StrInterpChunk, span(12, 15)),
                (Token::DqStrInterpEnd, span(15, 16)),
                (Token::Eof, span(16, 16)),
            ],
            Ok(()),
        );

        test_lex(
            br#"$'foo('baz')bar'"#,
            &[
                (Token::SqStringInterpStart, span(0, 2)),
                (Token::StrInterpChunk, span(2, 5)),
                (Token::StrInterpLParen, span(5, 6)),
                (Token::SingleQuotedString, span(6, 11)),
                (Token::StrInterpRParen, span(11, 12)),
                (Token::StrInterpChunk, span(12, 15)),
                (Token::SqStrInterpEnd, span(15, 16)),
                (Token::Eof, span(16, 16)),
            ],
            Ok(()),
        );
    }

    #[test]
    fn nested_interpolation_keeps_delimiters_separate() {
        let mut source = "1".to_owned();
        for _ in 0..32 {
            source = format!("$\"({source})\"");
        }
        let (tokens, result) = lex(source.as_bytes(), 0);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            tokens
                .tokens
                .iter()
                .filter(|token| **token == Token::DqStringInterpStart)
                .count(),
            32,
        );
    }
}
