//! Literal decoding shared by direct IR lowering and compile-time metadata.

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
