//! Small HTML/entity and case-insensitive helpers shared across `lyra-apple`.

use std::borrow::Cow;

/// Decode the entities Apple puts in editorial notes and TTML (`&amp;`, `&#39;`, …).
/// Borrows the input unchanged when it contains no `&`.
pub(crate) fn decode_entities(input: &str) -> Cow<'_, str> {
    let Some(first) = input.find('&') else {
        return Cow::Borrowed(input);
    };
    let mut out = String::with_capacity(input.len());
    out.push_str(&input[..first]);
    let mut rest = &input[first..];
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        if let Some(end) = rest.find(';')
            && let Some(ch) = decode_entity(&rest[1..end])
        {
            out.push(ch);
            rest = &rest[end + 1..];
            continue;
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            let rest = entity.strip_prefix('#')?;
            let code = if let Some(hex) = rest.strip_prefix(['x', 'X']) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                rest.parse().ok()?
            };
            char::from_u32(code)
        }
    }
}

pub(crate) fn collapse_ws(input: &str) -> String {
    normalize_display(input)
}

/// Collapse Unicode spaces, including NBSP, into a single ASCII space.
///
/// Fast-paths clean ASCII strings (no leading/trailing space, no consecutive spaces,
/// no control characters) with a single copy.
pub(crate) fn normalize_display(input: &str) -> String {
    let bytes = input.as_bytes();
    if is_clean_ascii_display(bytes) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut pending_space = false;
    for ch in input.chars() {
        if is_display_space(ch) {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

#[inline]
pub(crate) fn is_clean_ascii_display_str(input: &str) -> bool {
    is_clean_ascii_display(input.as_bytes())
}

#[inline]
fn is_clean_ascii_display(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    if bytes[0] == b' ' || bytes[bytes.len() - 1] == b' ' {
        return false;
    }
    let mut prev_space = false;
    for &b in bytes {
        if !(0x20..=0x7E).contains(&b) {
            return false;
        }
        let space = b == b' ';
        if space && prev_space {
            return false;
        }
        prev_space = space;
    }
    true
}

#[inline]
pub(crate) fn is_display_space(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '\u{00A0}' | '\u{1680}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
        )
        || ('\u{2000}'..='\u{200A}').contains(&ch)
}

/// Drop tags, decode entities, collapse whitespace, and drop spaces before punctuation.
pub(crate) fn strip_html(input: &str) -> String {
    let raw: Cow<'_, str> = if input.contains('<') {
        let mut buf = String::with_capacity(input.len());
        let mut in_tag = false;
        for ch in input.chars() {
            if ch == '<' {
                in_tag = true;
                if !buf.is_empty() && !buf.ends_with(' ') {
                    buf.push(' ');
                }
            } else if in_tag {
                if ch == '>' {
                    in_tag = false;
                }
            } else {
                buf.push(ch);
            }
        }
        Cow::Owned(buf)
    } else {
        Cow::Borrowed(input)
    };
    let decoded = decode_entities(&raw);
    let mut out = String::with_capacity(decoded.len());
    let mut pending_space = false;
    for ch in decoded.chars() {
        if is_display_space(ch) {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if !matches!(ch, ',' | '.' | ';' | ':' | '!' | '?') {
                out.push(' ');
            }
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

pub(crate) fn strip_comments(input: &str) -> Cow<'_, str> {
    let Some(first) = input.find("<!--") else {
        return Cow::Borrowed(input);
    };
    let mut out = String::with_capacity(input.len());
    out.push_str(&input[..first]);
    let mut rest = &input[first..];
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 4..].find("-->") {
            rest = &rest[start + 4 + end + 3..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

pub(crate) fn find_ignore_ascii_case(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

pub(crate) fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    find_ignore_ascii_case(haystack, needle).is_some()
}

pub(crate) fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack.len() >= prefix.len()
        && haystack.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nbsp_in_names_becomes_a_normal_space() {
        assert_eq!(
            normalize_display("Wolfgang Amadeus\u{a0}Mozart"),
            "Wolfgang Amadeus Mozart"
        );
        assert_eq!(normalize_display("  daft\u{2003}punk  "), "daft punk");
        assert_eq!(normalize_display("\u{a0}"), "");
        assert_eq!(normalize_display("One More Time"), "One More Time");
    }
}
