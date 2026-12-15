//! Rust body lexical validation.

/// True when `body` starts with `{`, ends with `}`, and the braces outside
/// string literals, character literals and comments balance without the
/// first brace closing before the last byte.
pub(crate) fn braces_balanced(body: &str) -> bool {
    let b = body.as_bytes();
    if b.first() != Some(&b'{') || b.last() != Some(&b'}') {
        return false;
    }
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b'{' => depth += 1,
            b'}' => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
                if depth == 0 && i + 1 != b.len() {
                    return false;
                }
            }
            b'"' => i = skip_string(b, i),
            b'r' if b[i..].starts_with(b"r\"") || b[i..].starts_with(b"r#") => {
                if let Some(end) = skip_raw_string(b, i) {
                    i = end;
                    continue;
                }
            }
            b'b' if b[i..].starts_with(b"b\"") => i = skip_string(b, i + 1),
            b'b' if b[i..].starts_with(b"br\"") || b[i..].starts_with(b"br#") => {
                if let Some(end) = skip_raw_string(b, i + 1) {
                    i = end;
                    continue;
                }
            }
            b'\'' => {
                // A char literal is `'x'` or `'\..'`; anything else is a lifetime.
                if let Some(end) = skip_char_literal(b, i) {
                    i = end;
                    continue;
                }
            }
            b'/' if b[i..].starts_with(b"//") => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b[i..].starts_with(b"/*") => {
                let mut level = 0usize;
                while i < b.len() {
                    if b[i..].starts_with(b"/*") {
                        level += 1;
                        i += 2;
                    } else if b[i..].starts_with(b"*/") {
                        level -= 1;
                        i += 2;
                        if level == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    depth == 0
}

/// Index of the closing quote of the string that opens at `b[at] == b'"'`.
fn skip_string(b: &[u8], at: usize) -> usize {
    let mut i = at + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return i,
            _ => i += 1,
        }
    }
    b.len()
}

/// Index after the raw string that opens at `b[at] == b'r'`, or `None`.
fn skip_raw_string(b: &[u8], at: usize) -> Option<usize> {
    let mut i = at + 1;
    let mut hashes = 0usize;
    while i < b.len() && b[i] == b'#' {
        hashes += 1;
        i += 1;
    }
    if b.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    while i < b.len() {
        if b[i] == b'"'
            && b[i + 1..]
                .iter()
                .take(hashes)
                .filter(|c| **c == b'#')
                .count()
                == hashes
        {
            return Some(i + 1 + hashes);
        }
        i += 1;
    }
    Some(b.len())
}

/// Index after a char literal opening at `b[at] == b'\''`, or `None` for a
/// lifetime or label.
fn skip_char_literal(b: &[u8], at: usize) -> Option<usize> {
    let rest = &b[at + 1..];
    if rest.first() == Some(&b'\\') {
        // Escaped: find the closing quote.
        let mut i = 1;
        while i < rest.len() {
            if rest[i] == b'\'' {
                return Some(at + 1 + i + 1);
            }
            i += 1;
        }
        return None;
    }
    // One UTF-8 character then a quote.
    let s = std::str::from_utf8(rest).ok()?;
    let mut chars = s.char_indices();
    let (_, c) = chars.next()?;
    let next = at + 1 + c.len_utf8();
    (b.get(next) == Some(&b'\'')).then_some(next + 1)
}
