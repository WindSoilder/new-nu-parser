//! Literal decoding shared by direct IR lowering and compile-time metadata.

/// Unit spelling is context-sensitive: duration units are case-sensitive while
/// filesize suffixes accept the case-insensitive spellings used by Nushell.
pub fn unit(source: &str) -> Option<nu_protocol::Unit> {
    use nu_protocol::{FilesizeUnit as F, Unit};
    let filesize = match source.to_ascii_lowercase().as_str() {
        "b" => Some(F::B),
        "kb" => Some(F::KB),
        "mb" => Some(F::MB),
        "gb" => Some(F::GB),
        "tb" => Some(F::TB),
        "pb" => Some(F::PB),
        "eb" => Some(F::EB),
        "kib" => Some(F::KiB),
        "mib" => Some(F::MiB),
        "gib" => Some(F::GiB),
        "tib" => Some(F::TiB),
        "pib" => Some(F::PiB),
        "eib" => Some(F::EiB),
        _ => None,
    };
    filesize.map(Unit::Filesize).or_else(|| match source {
        "μs" => Some(Unit::Microsecond),
        _ => source.parse().ok(),
    })
}

pub fn quantity_unit(source: &str) -> Option<(usize, nu_protocol::Unit)> {
    let suffix = source
        .char_indices()
        .rev()
        .find(|(_, ch)| !ch.is_alphabetic())
        .map(|(index, ch)| index + ch.len_utf8())?;
    Some((suffix, unit(&source[suffix..])?))
}

pub fn unit_value(source: &str, span: nu_protocol::Span) -> Result<nu_protocol::Value, String> {
    let (suffix, unit) = quantity_unit(source).ok_or("invalid literal unit")?;
    let number = source[..suffix].replace('_', "");
    // Scale exact integers in a wide integer first. Floating-point conversion
    // must not round i64::MAX to the first unrepresentable positive value.
    let one = unit
        .build_value(1, span)
        .map_err(|error| error.to_string())?;
    let factor = match one {
        nu_protocol::Value::Duration { val, .. } => val,
        nu_protocol::Value::Filesize { val, .. } => val.get(),
        _ => return Err("invalid literal unit".into()),
    };
    let value = if let Ok(number) = number.parse::<i128>() {
        number
            .checked_mul(i128::from(factor))
            .and_then(|value| i64::try_from(value).ok())
    } else {
        number
            .parse::<f64>()
            .ok()
            .map(|number| number * factor as f64)
            .filter(|value| {
                value.is_finite() && *value >= i64::MIN as f64 && *value < i64::MAX as f64
            })
            .map(|value| value as i64)
    }
    .ok_or_else(|| format!("invalid or out-of-range unit literal `{source}`"))?;
    Ok(if matches!(unit, nu_protocol::Unit::Filesize(_)) {
        nu_protocol::Value::filesize(nu_protocol::Filesize::new(value), span)
    } else {
        nu_protocol::Value::duration(value, span)
    })
}

pub fn datetime(source: &str) -> Result<nu_protocol::DateTime, String> {
    source
        .parse()
        .or_else(|_| format!("{source}T00:00:00+00:00").parse())
        .or_else(|_| format!("{source}+00:00").parse())
        .map_err(|error: nu_protocol::DateParseError| error.to_string())
}

pub fn binary(source: &str) -> Result<Vec<u8>, String> {
    let contents = source
        .strip_prefix("0x[")
        .and_then(|s| s.strip_suffix(']'))
        .ok_or("invalid binary literal")?;
    let mut digits: String = contents
        .lines()
        .flat_map(|line| line.split('#').next().unwrap_or("").chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("binary literals require hexadecimal digits".into());
    }
    if digits.len() % 2 != 0 {
        digits.insert(0, '0');
    }
    digits
        .as_bytes()
        .chunks_exact(2)
        .map(|chunk| {
            let pair = std::str::from_utf8(chunk).map_err(|_| "invalid binary literal")?;
            u8::from_str_radix(pair, 16).map_err(|_| "invalid binary literal".into())
        })
        .collect()
}

pub fn integer(source: &str) -> Result<i64, String> {
    let cleaned = source.replace('_', "");
    let (sign, number) = cleaned
        .strip_prefix('-')
        .map_or(("", cleaned.as_str()), |rest| ("-", rest));
    let (radix, digits) = if let Some(rest) = number.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = number.strip_prefix("0o") {
        (8, rest)
    } else if let Some(rest) = number.strip_prefix("0b") {
        (2, rest)
    } else {
        (10, number)
    };
    i64::from_str_radix(&format!("{sign}{digits}"), radix)
        .map_err(|_| format!("invalid or out-of-range integer literal `{source}`"))
}

pub fn float(source: &str) -> Result<f64, String> {
    source
        .replace('_', "")
        .parse::<f64>()
        .map_err(|_| format!("invalid float literal `{source}`"))
}

/// Decode a whole token. Interpolation chunks have their own decoding context.
pub fn string(source: &str) -> Result<String, String> {
    if let Some(inner) = source.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        string_chunk(inner, true)
    } else if let Some(inner) = source.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        Ok(inner.to_owned())
    } else if let Some(inner) = source.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
        Ok(inner.to_owned())
    } else {
        Ok(source.to_owned())
    }
}

pub fn raw_string(source: &str) -> Result<String, String> {
    let quote = source.find('\'').ok_or("invalid raw string delimiter")?;
    let prefix = &source[..quote];
    let hashes = prefix
        .strip_prefix('r')
        .ok_or("invalid raw string prefix")?;
    if !hashes.bytes().all(|b| b == b'#') {
        return Err("invalid raw string delimiter".into());
    }
    let suffix = format!("'{hashes}");
    let body = source[quote + 1..]
        .strip_suffix(&suffix)
        .ok_or("invalid raw string terminator")?;
    Ok(body.to_owned())
}

/// Decode local cell-path syntax without an upstream parser or expression.
/// Quotes delimit one string member; unquoted dots delimit nested members.
pub fn cell_path(
    source: &str,
    span: nu_protocol::Span,
) -> Result<nu_protocol::ast::CellPath, String> {
    use nu_protocol::ast::{CellPath, PathMember};
    use nu_protocol::casing::Casing;
    let (source, prefix) = source
        .strip_prefix("$.")
        .map_or((source, 0), |source| (source, 2));
    if source.is_empty() {
        return Ok(CellPath { members: vec![] });
    }
    let mut slices = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    for (offset, ch) in source.char_indices() {
        if let Some(delimiter) = quote {
            if escaped {
                escaped = false;
            } else if delimiter == '"' && ch == '\\' {
                escaped = true;
            } else if ch == delimiter {
                quote = None;
            }
        } else if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
        } else if ch == '.' {
            slices.push((start, offset));
            start = offset + 1;
        }
    }
    if quote.is_some() {
        return Err("Unclosed quoted cell-path member".into());
    }
    slices.push((start, source.len()));
    let mut members = Vec::with_capacity(slices.len());
    for (start, end) in slices {
        let mut text = &source[start..end];
        if text.is_empty() {
            return Err("Cell-path member cannot be empty".into());
        }
        let mut optional = false;
        let mut insensitive = false;
        while let Some(last) = text.chars().last() {
            if last == '?' {
                optional = true;
                text = &text[..text.len() - 1];
            } else if last == '!' {
                insensitive = true;
                text = &text[..text.len() - 1];
            } else {
                break;
            }
        }
        if text.is_empty() {
            return Err("Cell-path member cannot be empty".into());
        }
        let member_span =
            nu_protocol::Span::new(span.start + prefix + start, span.start + prefix + end);
        let quoted =
            matches!(text.as_bytes().first(), Some(b'\'' | b'"' | b'`')) || text.starts_with("r#");
        if !quoted && text.bytes().all(|byte| byte.is_ascii_digit()) {
            members.push(PathMember::Int {
                val: text.parse().map_err(|_| "Cell-path index is too large")?,
                span: member_span,
                optional,
            });
        } else if !quoted
            && text.starts_with('-')
            && text[1..].bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err("Cell-path indices must be nonnegative".into());
        } else {
            let val = if text.starts_with("r#") {
                raw_string(text)?
            } else {
                string(text)?
            };
            members.push(PathMember::String {
                val,
                span: member_span,
                optional,
                casing: if insensitive {
                    Casing::Insensitive
                } else {
                    Casing::Sensitive
                },
            });
        }
    }
    Ok(CellPath { members })
}

pub fn string_chunk(source: &str, escapes: bool) -> Result<String, String> {
    if !escapes {
        return Ok(source.to_owned());
    }
    let mut result = Vec::with_capacity(source.len());
    let mut chars = source.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
            continue;
        }
        let escaped = chars.next().ok_or("incomplete string escape")?;
        let decoded = match escaped {
            '"' | '\'' | '\\' | '/' | '(' | ')' | '{' | '}' | '$' | '^' | '#' | '|' | '~' | ' ' => {
                escaped
            }
            'a' => '\u{7}',
            'b' => '\u{8}',
            'e' => '\u{1b}',
            'n' => '\n',
            'f' => '\u{c}',
            'r' => '\r',
            't' => '\t',
            '0' => '\0',
            'x' => {
                let mut byte = 0;
                for _ in 0..2 {
                    let digit = chars
                        .next()
                        .and_then(|ch| ch.to_digit(16))
                        .ok_or("expected two hexadecimal digits after \\x")?;
                    byte = byte * 16 + digit as u8;
                }
                result.push(byte);
                continue;
            }
            'u' => {
                if chars.next() != Some('{') {
                    return Err("expected `{` after \\u".into());
                }
                let mut codepoint = 0;
                let mut count = 0;
                loop {
                    match chars.next() {
                        Some('}') if count > 0 => break,
                        Some(ch) if count < 6 => {
                            let digit = ch.to_digit(16).ok_or("invalid Unicode escape")?;
                            codepoint = codepoint * 16 + digit;
                            count += 1;
                        }
                        _ => return Err("invalid or incomplete Unicode escape".into()),
                    }
                }
                char::from_u32(codepoint).ok_or("invalid Unicode codepoint")?
            }
            other => return Err(format!("unsupported string escape `\\{other}`")),
        };
        result.extend_from_slice(decoded.encode_utf8(&mut [0; 4]).as_bytes());
    }
    String::from_utf8(result).map_err(|_| "string escapes produce invalid UTF-8".into())
}
