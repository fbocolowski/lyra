//! Hand-rolled Apple Music TTML reader.
//!
//! Line timings come from `<p begin end>`. Word and syllable timings come from
//! `<span begin end>` leaves: a timed parent with timed children is a word split
//! into syllables, and the parent itself is not emitted. Background-vocal spans
//! (`ttm:role="x-bg"`, `itunes:vocal="background"`) stay inline in document order
//! and set [`LyricWord::background`]. A `ttm:agent` on the line, or on a `<div>`
//! that wraps it, is [`LyricLine::agent`]. Concatenating [`LyricWord::text`]
//! rebuilds the displayed line, including the spaces between words. Lines with
//! no word-level timing get an empty `words` vec.

use lyra_core::{LyricLine, LyricWord, Lyrics};

use crate::text::{collapse_ws, decode_entities, strip_comments};

struct RawLine {
    start: Option<u64>,
    end: Option<u64>,
    text: String,
    words: Vec<LyricWord>,
    agent: Option<String>,
}

struct Fragment {
    text: String,
    start: Option<u64>,
    end: Option<u64>,
    timed: bool,
    background: bool,
}

/// Flatten `<p begin="…" end="…">` lines. `synced` is true when any line has a begin time.
/// A missing `end` is filled from the next line's begin so a line is not treated as already over.
pub(crate) fn parse_ttml(ttml: &str) -> Lyrics {
    let cleaned = strip_comments(ttml);
    let doc_preserve = document_preserves_space(&cleaned);
    let mut raw = Vec::new();
    let mut synced = false;
    let mut index = 0;
    let mut div_agents: Vec<Option<String>> = Vec::new();
    while index < cleaned.len() {
        let Some(open_at) = find_p_tag(&cleaned, index) else {
            break;
        };
        let Some(tag_end) = find_tag_end(&cleaned, open_at) else {
            break;
        };
        let open = &cleaned[open_at..=tag_end];
        scan_div_agents(&cleaned[index..open_at], &mut div_agents);
        let (inner, next) = if open.ends_with("/>") {
            ("", tag_end + 1)
        } else {
            match find_close_p(&cleaned, tag_end + 1) {
                Some(close_at) => (&cleaned[tag_end + 1..close_at], close_at + 4),
                None => (&cleaned[tag_end + 1..], cleaned.len()),
            }
        };
        let start = attr(open, "begin").and_then(parse_time);
        let end = attr(open, "end").and_then(parse_time);
        synced |= start.is_some();
        let preserve =
            attr(open, "xml:space").map_or(doc_preserve, |v| v.eq_ignore_ascii_case("preserve"));
        let text = line_text(open, inner, preserve);
        if !text.is_empty() {
            let mut words = line_words(inner, preserve, start, end);
            if !words.is_empty() && !words_match_text(&words, &text) {
                words.clear();
            }
            let agent = attr(open, "ttm:agent")
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .or_else(|| div_agents.iter().rev().find_map(Clone::clone));
            raw.push(RawLine {
                start,
                end,
                text,
                words,
                agent,
            });
        }
        if next <= index {
            break;
        }
        index = next;
    }
    fill_missing_ends(&mut raw);
    Lyrics {
        lines: raw
            .into_iter()
            .map(|line| LyricLine {
                start_ms: line.start.unwrap_or(0),
                end_ms: line.end.unwrap_or(0),
                text: line.text,
                words: line.words,
                agent: line.agent,
            })
            .collect(),
        synced,
    }
}

fn words_match_text(words: &[LyricWord], text: &str) -> bool {
    let mut rest = text;
    for word in words {
        let Some(after) = rest.strip_prefix(word.text.as_str()) else {
            return false;
        };
        rest = after;
    }
    rest.is_empty()
}

/// A line with a begin and no end lasts until the next timed line.
fn fill_missing_ends(lines: &mut [RawLine]) {
    for i in 0..lines.len() {
        if lines[i].end.is_some() {
            continue;
        }
        let Some(start) = lines[i].start else {
            continue;
        };
        if let Some(end) = lines[i + 1..]
            .iter()
            .find_map(|line| line.start.filter(|&next| next > start))
        {
            lines[i].end = Some(end);
        }
    }
}

/// Apple times: `1:02.345`, `12.3s`, `00:01:02.345`, `1.5h`, `90m`, `100ms`, `1h2m3.5s`.
pub(crate) fn parse_time(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    if trimmed
        .bytes()
        .any(|b| matches!(b, b'h' | b'H' | b'm' | b'M'))
    {
        return parse_metric_time(trimmed);
    }
    let trimmed = trimmed.strip_suffix(['s', 'S']).unwrap_or(trimmed).trim();
    parse_clock(trimmed)
}

/// `h` / `m` / `s` / `ms` offsets. `1.5h` is an hour and a half, not 1.5 seconds.
fn parse_metric_time(raw: &str) -> Option<u64> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut total: u64 = 0;
    let mut saw = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        if bytes[i] != b'.' && !bytes[i].is_ascii_digit() {
            return None;
        }
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
            i += 1;
        }
        let number: f64 = raw[start..i].parse().ok()?;
        if !number.is_finite() || number < 0.0 {
            return None;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let (mult, width) = match bytes.get(i).map(u8::to_ascii_lowercase) {
            Some(b'm')
                if bytes
                    .get(i + 1)
                    .is_some_and(|b| b.eq_ignore_ascii_case(&b's')) =>
            {
                (1.0, 2)
            }
            Some(b'h') => (3_600_000.0, 1),
            Some(b'm') => (60_000.0, 1),
            Some(b's') => (1_000.0, 1),
            _ => return None,
        };
        i += width;
        let millis = number * mult;
        if !millis.is_finite() {
            return None;
        }
        total = total.checked_add(millis.round() as u64)?;
        saw = true;
    }
    saw.then_some(total)
}

/// Clock time `h:m:s.fraction` (at most three fields) or a bare number of seconds.
fn parse_clock(trimmed: &str) -> Option<u64> {
    let (int_part, frac) = trimmed.split_once('.').unwrap_or((trimmed, ""));
    if int_part.is_empty() {
        return None;
    }
    let mut seconds: u64 = 0;
    let mut count = 0usize;
    for part in int_part.split(':') {
        count += 1;
        // `hh:mm:ss:ff` is frames, not another hour field.
        if part.is_empty() || count > 3 {
            return None;
        }
        seconds = seconds.checked_mul(60)?.checked_add(part.parse().ok()?)?;
    }
    let mut millis = seconds.checked_mul(1000)?;
    if !frac.is_empty() {
        let (mut frac_ms, mut scale, mut saw_digit) = (0u64, 100u64, false);
        for b in frac.bytes().filter(u8::is_ascii_digit) {
            saw_digit = true;
            if scale > 0 {
                frac_ms += u64::from(b - b'0') * scale;
                scale /= 10;
            }
        }
        if !saw_digit {
            return None;
        }
        millis = millis.checked_add(frac_ms)?;
    }
    Some(millis)
}

fn line_text(open_tag: &str, inner: &str, preserve: bool) -> String {
    let mut text = text_nodes(inner);
    if text.trim().is_empty()
        && let Some(value) = attr(open_tag, "text")
    {
        text = value.to_string();
    }
    let decoded = decode_entities(&text);
    if preserve {
        let trimmed = decoded.trim();
        if !trimmed.bytes().any(|b| matches!(b, b'\n' | b'\r' | b'\t')) {
            return trimmed.to_string();
        }
        trimmed
            .chars()
            .map(|ch| match ch {
                '\n' | '\r' | '\t' => ' ',
                other => other,
            })
            .collect()
    } else {
        collapse_ws(&decoded)
    }
}

fn document_preserves_space(source: &str) -> bool {
    let Some(open_at) = source.find("<tt") else {
        return false;
    };
    let Some(tag_end) = find_tag_end(source, open_at) else {
        return false;
    };
    attr(&source[open_at..=tag_end], "xml:space")
        .is_some_and(|v| v.eq_ignore_ascii_case("preserve"))
}

/// Character data, plus `text="…"` on empty child elements (Apple sometimes uses that).
fn text_nodes(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut rest = inner;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('>') else {
            return out;
        };
        let tag = &rest[start..=start + end];
        if tag.ends_with("/>")
            && let Some(value) = attr(tag, "text")
        {
            out.push_str(value);
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

#[inline]
fn is_tag_boundary(next: Option<u8>) -> bool {
    matches!(next, Some(b) if b.is_ascii_whitespace() || b == b'>' || b == b'/')
}

fn find_p_tag(source: &str, mut from: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    while let Some(rel) = source[from..].find('<') {
        let i = from + rel;
        if bytes
            .get(i + 1)
            .is_some_and(|b| b.eq_ignore_ascii_case(&b'p'))
            && is_tag_boundary(bytes.get(i + 2).copied())
        {
            return Some(i);
        }
        from = i + 1;
    }
    None
}

fn find_tag_end(source: &str, open_at: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut i = open_at + 1;
    let mut quote = 0u8;
    while i < bytes.len() {
        let b = bytes[i];
        if quote == 0 && (b == b'"' || b == b'\'') {
            quote = b;
        } else if quote != 0 && b == quote {
            quote = 0;
        } else if quote == 0 && b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_close_p(source: &str, mut from: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    while let Some(rel) = source[from..].find('<') {
        let i = from + rel;
        if bytes
            .get(i..i + 4)
            .is_some_and(|w| w.eq_ignore_ascii_case(b"</p>"))
        {
            return Some(i);
        }
        from = i + 1;
    }
    None
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let nb = name.as_bytes();
    let mut i = 0;
    while i + nb.len() < bytes.len() {
        let boundary =
            i == 0 || bytes[i - 1].is_ascii_whitespace() || matches!(bytes[i - 1], b'<' | b'/');
        if boundary && bytes[i..i + nb.len()].eq_ignore_ascii_case(nb) {
            let mut c = i + nb.len();
            while c < bytes.len() && bytes[c].is_ascii_whitespace() {
                c += 1;
            }
            if bytes.get(c) == Some(&b'=') {
                c += 1;
                while c < bytes.len() && bytes[c].is_ascii_whitespace() {
                    c += 1;
                }
                if let Some(&q @ (b'"' | b'\'')) = bytes.get(c) {
                    let start = c + 1;
                    let stop = bytes[start..]
                        .iter()
                        .position(|&b| b == q)
                        .map_or(bytes.len(), |d| start + d);
                    return Some(&tag[start..stop]);
                }
            }
        }
        i += 1;
    }
    None
}

/// Timed `<span>` leaves in document order. Untimed lines return an empty vec immediately.
fn line_words(
    inner: &str,
    preserve: bool,
    line_start: Option<u64>,
    line_end: Option<u64>,
) -> Vec<LyricWord> {
    if !contains_timed_span(inner) {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    collect_chunks_in(inner, false, &mut chunks);
    if !chunks.iter().any(|c| c.timed) {
        return Vec::new();
    }
    let mut runs = if preserve {
        preserve_runs(&chunks)
    } else {
        collapse_runs(&chunks)
    };
    runs = attach_loose_space(runs);
    runs = absorb_loose_punctuation(runs);
    if !runs.iter().any(|r| r.timed) {
        return Vec::new();
    }
    fill_word_times(&mut runs, line_start, line_end);
    runs.into_iter()
        .filter(|r| !r.text.is_empty())
        .map(|r| LyricWord {
            start_ms: r.start.unwrap_or(0),
            end_ms: r.end.unwrap_or(0),
            text: r.text,
            background: r.background,
        })
        .collect()
}

fn fill_word_times(runs: &mut [Fragment], line_start: Option<u64>, line_end: Option<u64>) {
    for i in 0..runs.len() {
        if runs[i].end.is_some() {
            continue;
        }
        let start = runs[i].start;
        let inferred = runs[i + 1..]
            .iter()
            .find_map(|r| r.start)
            .filter(|next| start.is_none_or(|begin| *next > begin));
        runs[i].end =
            inferred.or_else(|| line_end.filter(|end| start.is_none_or(|begin| *end > begin)));
    }
    for i in 0..runs.len() {
        if runs[i].start.is_none() {
            let prev = (i > 0)
                .then(|| runs[i - 1].end.or(runs[i - 1].start))
                .flatten();
            runs[i].start = prev.or(line_start);
        }
    }
    for run in runs.iter_mut() {
        let start = *run.start.get_or_insert(0);
        run.end.get_or_insert(start);
    }
}

/// Glues space-only runs onto the following run (or trailing space onto the previous) in O(N).
fn attach_loose_space(runs: Vec<Fragment>) -> Vec<Fragment> {
    let mut out: Vec<Fragment> = Vec::with_capacity(runs.len());
    let mut pending = String::new();
    for mut run in runs {
        if !run.text.is_empty() && run.text.chars().all(char::is_whitespace) {
            pending.push_str(&run.text);
            continue;
        }
        if !pending.is_empty() {
            pending.push_str(&run.text);
            run.text = std::mem::take(&mut pending);
        }
        out.push(run);
    }
    if !pending.is_empty()
        && let Some(last) = out.last_mut()
    {
        last.text.push_str(&pending);
    }
    out
}

/// Glues untimed bare punctuation onto the preceding run (or leading onto the first) in O(N).
fn absorb_loose_punctuation(runs: Vec<Fragment>) -> Vec<Fragment> {
    let mut out: Vec<Fragment> = Vec::with_capacity(runs.len());
    let mut leading = String::new();
    for mut run in runs {
        if !run.timed && !run.text.is_empty() && run.text.chars().all(|c| !c.is_alphanumeric()) {
            if let Some(prev) = out.last_mut() {
                prev.text.push_str(&run.text);
            } else {
                leading.push_str(&run.text);
            }
            continue;
        }
        if !leading.is_empty() {
            leading.push_str(&run.text);
            run.text = std::mem::take(&mut leading);
        }
        out.push(run);
    }
    out
}

fn preserve_runs(chunks: &[Fragment]) -> Vec<Fragment> {
    let mut flat = String::new();
    let mut ranges = Vec::with_capacity(chunks.len());
    for (idx, chunk) in chunks.iter().enumerate() {
        let start = flat.len();
        for ch in chunk.text.chars() {
            flat.push(match ch {
                '\n' | '\r' | '\t' => ' ',
                other => other,
            });
        }
        if flat.len() > start {
            ranges.push((start, flat.len(), idx));
        }
    }
    let trim_start = flat.len() - flat.trim_start().len();
    let trim_end = flat.trim_end().len();
    if trim_start >= trim_end {
        return Vec::new();
    }
    let mut runs = Vec::with_capacity(ranges.len());
    for (start, end, idx) in ranges {
        let (s, e) = (start.max(trim_start), end.min(trim_end));
        if s < e {
            push_run(&mut runs, &flat[s..e], &chunks[idx]);
        }
    }
    runs
}

/// Single-pass whitespace collapsing preserving chunk ownership without intermediate char Vecs.
fn collapse_runs(chunks: &[Fragment]) -> Vec<Fragment> {
    let mut runs = Vec::with_capacity(chunks.len());
    let mut buf = String::new();
    let mut cur_owner: Option<usize> = None;
    let mut seen_non_ws = false;
    let mut pending_space: Option<usize> = None;

    let emit = |ch: char,
                owner_idx: usize,
                cur_owner: &mut Option<usize>,
                buf: &mut String,
                runs: &mut Vec<Fragment>| {
        if let Some(prev) = *cur_owner
            && prev != owner_idx
        {
            push_run(runs, buf, &chunks[prev]);
            buf.clear();
        }
        *cur_owner = Some(owner_idx);
        buf.push(ch);
    };

    for (idx, chunk) in chunks.iter().enumerate() {
        for ch in chunk.text.chars() {
            if ch.is_whitespace() {
                if seen_non_ws && pending_space.is_none() {
                    pending_space = Some(idx);
                }
            } else {
                seen_non_ws = true;
                if let Some(sp_owner) = pending_space.take() {
                    emit(' ', sp_owner, &mut cur_owner, &mut buf, &mut runs);
                }
                emit(ch, idx, &mut cur_owner, &mut buf, &mut runs);
            }
        }
    }
    if let Some(idx) = cur_owner
        && !buf.is_empty()
    {
        push_run(&mut runs, &buf, &chunks[idx]);
    }
    runs
}

fn push_run(runs: &mut Vec<Fragment>, text: &str, chunk: &Fragment) {
    if text.is_empty() {
        return;
    }
    if let Some(prev) = runs.last_mut()
        && !prev.timed
        && !chunk.timed
        && prev.background == chunk.background
    {
        prev.text.push_str(text);
        return;
    }
    runs.push(Fragment {
        text: text.to_string(),
        start: chunk.start,
        end: chunk.end,
        timed: chunk.timed,
        background: chunk.background,
    });
}

fn collect_chunks_in(source: &str, inherited: bool, chunks: &mut Vec<Fragment>) {
    let mut rest = source;
    let mut plain = String::new();
    let mut bg_stack = vec![inherited];
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            plain.push_str(rest);
            break;
        };
        plain.push_str(&rest[..lt]);
        let Some(tag_end) = find_tag_end(rest, lt) else {
            plain.push_str(&rest[lt..]);
            break;
        };
        let tag = &rest[lt..=tag_end];
        let after = &rest[tag_end + 1..];
        let bg = *bg_stack.last().unwrap_or(&false);
        let empty = tag.ends_with("/>");
        if is_tag_open_at(tag, 0, b"span") {
            if !empty {
                flush_plain(&mut plain, chunks, bg);
                let (inner, next) = match find_close_span(after) {
                    Some(close_at) => {
                        let consumed = find_tag_end(after, close_at).map_or(after.len(), |e| e + 1);
                        (&after[..close_at], &after[consumed..])
                    }
                    None => (after, ""),
                };
                push_span(tag, inner, chunks, bg);
                rest = next;
                continue;
            }
            if let Some((start, end)) = span_timing(tag) {
                flush_plain(&mut plain, chunks, bg);
                if let Some(value) = attr(tag, "text") {
                    chunks.push(Fragment {
                        text: decode_entities(value).into_owned(),
                        start,
                        end,
                        timed: true,
                        background: bg || is_background(tag),
                    });
                }
                rest = after;
                continue;
            }
        }
        if tag.as_bytes().get(1) == Some(&b'/') {
            flush_plain(&mut plain, chunks, bg);
            if bg_stack.len() > 1 {
                bg_stack.pop();
            }
        } else if !empty {
            flush_plain(&mut plain, chunks, bg);
            bg_stack.push(bg || is_background(tag));
        }
        if empty && let Some(value) = attr(tag, "text") {
            plain.push_str(value);
        }
        rest = after;
    }
    flush_plain(&mut plain, chunks, *bg_stack.last().unwrap_or(&false));
}

fn flush_plain(plain: &mut String, chunks: &mut Vec<Fragment>, background: bool) {
    if plain.is_empty() {
        return;
    }
    let raw = std::mem::take(plain);
    let text = match decode_entities(&raw) {
        std::borrow::Cow::Borrowed(_) => raw,
        std::borrow::Cow::Owned(decoded) => decoded,
    };
    chunks.push(Fragment {
        text,
        start: None,
        end: None,
        timed: false,
        background,
    });
}

fn push_span(open_tag: &str, inner: &str, chunks: &mut Vec<Fragment>, inherited: bool) {
    let background = inherited || is_background(open_tag);
    if let Some((start, end)) = span_timing(open_tag)
        && !contains_timed_span(inner)
    {
        let raw = text_nodes(inner);
        if raw.is_empty() {
            return;
        }
        let text = match decode_entities(&raw) {
            std::borrow::Cow::Borrowed(_) => raw,
            std::borrow::Cow::Owned(decoded) => decoded,
        };
        chunks.push(Fragment {
            text,
            start,
            end,
            timed: true,
            background,
        });
        return;
    }
    collect_chunks_in(inner, background, chunks);
}

/// `ttm:role="x-bg"` or `itunes:vocal="background"`.
fn is_background(tag: &str) -> bool {
    attr(tag, "ttm:role").is_some_and(|role| {
        role.split(|c: char| c.is_ascii_whitespace() || c == ',')
            .any(|part| part.eq_ignore_ascii_case("x-bg"))
    }) || attr(tag, "itunes:vocal").is_some_and(|v| v.eq_ignore_ascii_case("background"))
}

/// Tracks `ttm:agent` on `<div>` elements that wrap the lines about to be read.
fn scan_div_agents(slice: &str, stack: &mut Vec<Option<String>>) {
    let mut i = 0;
    while let Some(rel) = slice[i..].find('<') {
        i += rel;
        let Some(tag_end) = find_tag_end(slice, i) else {
            break;
        };
        let tag = &slice[i..=tag_end];
        if is_tag_open_at(tag, 0, b"div") && !tag.ends_with("/>") {
            let own = attr(tag, "ttm:agent")
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string);
            let inherited = stack.last().and_then(Clone::clone);
            stack.push(own.or(inherited));
        } else if is_tag_close_at(tag, 0, b"div") {
            stack.pop();
        }
        i = tag_end + 1;
    }
}

fn span_timing(tag: &str) -> Option<(Option<u64>, Option<u64>)> {
    let start = attr(tag, "begin").and_then(parse_time);
    let end = attr(tag, "end").and_then(parse_time);
    (start.is_some() || end.is_some()).then_some((start, end))
}

fn contains_timed_span(source: &str) -> bool {
    let mut i = 0;
    while let Some(rel) = source[i..].find('<') {
        i += rel;
        if is_tag_open_at(source, i, b"span")
            && let Some(tag_end) = find_tag_end(source, i)
        {
            if span_timing(&source[i..=tag_end]).is_some() {
                return true;
            }
            i = tag_end + 1;
            continue;
        }
        i += 1;
    }
    false
}

#[inline]
fn is_tag_open_at(source: &str, i: usize, name: &[u8]) -> bool {
    let b = source.as_bytes();
    b.get(i) == Some(&b'<')
        && b.get(i + 1..i + 1 + name.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
        && is_tag_boundary(b.get(i + 1 + name.len()).copied())
}

#[inline]
fn is_tag_close_at(source: &str, i: usize, name: &[u8]) -> bool {
    let b = source.as_bytes();
    b.get(i..i + 2) == Some(b"</")
        && b.get(i + 2..i + 2 + name.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
        && is_tag_boundary(b.get(i + 2 + name.len()).copied())
}

fn find_close_span(source: &str) -> Option<usize> {
    let mut i = 0;
    let mut depth = 0i32;
    while let Some(rel) = source[i..].find('<') {
        i += rel;
        if is_tag_open_at(source, i, b"span")
            && let Some(tag_end) = find_tag_end(source, i)
        {
            if !source[i..=tag_end].ends_with("/>") {
                depth += 1;
            }
            i = tag_end + 1;
            continue;
        }
        if is_tag_close_at(source, i, b"span") {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
            i = find_tag_end(source, i).map_or(i + 1, |e| e + 1);
            continue;
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fixture_times_entities_and_spans() {
        let lyrics = parse_ttml(&crate::fixture("lyrics.ttml"));
        assert!(lyrics.synced);
        assert_eq!(lyrics.lines.len(), 4);
        assert_eq!(lyrics.lines[0].start_ms, 62_345);
        assert_eq!(lyrics.lines[0].end_ms, 66_100);
        assert_eq!(lyrics.lines[0].text, "We're up all night & get lucky");
        assert!(!lyrics.lines[0].text.contains("secret"));
        assert_eq!(lyrics.lines[1].start_ms, 12_300);
        assert_eq!(lyrics.lines[1].end_ms, 15_000);
        assert_eq!(lyrics.lines[1].text, "Line two");
        assert_eq!(lyrics.lines[2].start_ms, 62_345);
        assert_eq!(lyrics.lines[2].end_ms, 68_000);
        assert_eq!(lyrics.lines[2].text, "Around the world");
        assert_eq!(lyrics.lines[3].start_ms, 0);
        assert_eq!(lyrics.lines[3].text, "Untimed leftover");
        assert!(
            lyrics.lines[0].words.is_empty(),
            "styling spans are not words"
        );
        assert!(lyrics.lines[1].words.is_empty());
        assert!(lyrics.lines[3].words.is_empty());
        assert_eq!(
            lyrics.lines[2].words,
            vec![
                word(62_345, 63_000, "Around"),
                word(63_000, 68_000, " the world")
            ]
        );
        assert_words_rebuild(&lyrics);
    }

    #[test]
    fn untimed_lyrics_are_not_synced() {
        let lyrics =
            parse_ttml("<tt><body><div><p>Hello &amp; goodbye</p><p>Second</p></div></body></tt>");
        assert!(!lyrics.synced);
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].text, "Hello & goodbye");
        assert_eq!(lyrics.lines[0].start_ms, 0);
        assert!(lyrics.lines.iter().all(|line| line.words.is_empty()));
    }

    #[test]
    fn time_formats() {
        for (raw, expected) in [
            ("1:02.345", Some(62_345)),
            ("12.3s", Some(12_300)),
            ("00:01:02.345", Some(62_345)),
            ("15.0s", Some(15_000)),
            ("1:06.100", Some(66_100)),
            ("", None),
            ("nope", None),
            ("01:02:03.456", Some(3_723_456)),
            ("1:00:00", Some(3_600_000)),
            ("1.5h", Some(5_400_000)),
            ("2h", Some(7_200_000)),
            ("90m", Some(5_400_000)),
            ("100ms", Some(100)),
            ("1h2m3.5s", Some(3_723_500)),
            ("01:02:03:15", None),
        ] {
            assert_eq!(parse_time(raw), expected, "raw={raw}");
        }
    }

    #[test]
    fn missing_end_is_the_next_begin() {
        let ttml = r#"<tt><body><div>
            <p begin="1.0s">One</p>
            <p begin="4.5s" end="6s">Two</p>
            <p begin="8s">Last</p>
        </div></body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert!(lyrics.synced);
        assert_eq!(lyrics.lines[0].start_ms, 1_000);
        assert_eq!(lyrics.lines[0].end_ms, 4_500);
        assert_eq!(lyrics.lines[1].end_ms, 6_000);
        assert_eq!(lyrics.lines[2].end_ms, 0);
    }

    #[test]
    fn xml_space_preserve_keeps_internal_spaces() {
        assert_eq!(
            parse_ttml(r#"<tt xml:space="preserve"><body><div><p begin="1s" end="2s">hello  world</p></div></body></tt>"#).lines[0].text,
            "hello  world"
        );
        assert_eq!(
            parse_ttml(
                r#"<tt><body><div><p begin="1s" end="2s">hello  world</p></div></body></tt>"#
            )
            .lines[0]
                .text,
            "hello world"
        );
        assert_eq!(
            parse_ttml(r#"<tt xml:space="preserve"><body><div><p begin="1s" end="2s" xml:space="default">hello  world</p></div></body></tt>"#).lines[0].text,
            "hello world"
        );
    }

    #[test]
    fn malformed_ttml_does_not_panic() {
        assert!(parse_ttml("<p begin=\"1:00").lines.is_empty());
        let lyrics = parse_ttml("<p begin=\"1s\">no close");
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.lines[0].text, "no close");
        assert_eq!(lyrics.lines[0].end_ms, 0);
        assert!(lyrics.lines[0].words.is_empty());
    }

    #[test]
    fn word_spans_keep_spacing_times_and_entities() {
        let ttml = r#"<tt><body><div>
            <p begin="1.0s" end="4.0s"><span begin="1.0s" end="1.4s">We're</span> <span begin="1.4s" end="1.8s">up</span> <span begin="1.8s" end="2.4s">all</span> <span begin="2.4s" end="3.1s">night</span></p>
            <p begin="5s" end="7s"><span begin="5s" end="6s">Rock</span> <span begin="6s" end="7s">&amp; roll</span></p>
        </div></body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert_eq!(lyrics.lines[0].text, "We're up all night");
        assert_eq!(
            lyrics.lines[0].words,
            vec![
                word(1_000, 1_400, "We're"),
                word(1_400, 1_800, " up"),
                word(1_800, 2_400, " all"),
                word(2_400, 3_100, " night"),
            ]
        );
        assert_eq!(lyrics.lines[1].text, "Rock & roll");
        assert_eq!(lyrics.lines[1].words[1].text, " & roll");
        assert_words_rebuild(&lyrics);
    }

    #[test]
    fn nested_syllables_are_leaves_not_the_parent() {
        let ttml = r#"<tt><body><div><p begin="10s" end="12s"><span begin="10s" end="11.2s"><span begin="10.0s" end="10.4s">beau</span><span begin="10.4s" end="10.8s">ti</span><span begin="10.8s" end="11.2s">ful</span></span><span begin="11.2s" end="12s"> night</span></p></div></body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert_eq!(lyrics.lines[0].text, "beautiful night");
        assert_eq!(
            lyrics.lines[0].words,
            vec![
                word(10_000, 10_400, "beau"),
                word(10_400, 10_800, "ti"),
                word(10_800, 11_200, "ful"),
                word(11_200, 12_000, " night"),
            ]
        );
        assert!(
            !lyrics.lines[0]
                .words
                .iter()
                .any(|w| w.text == "beautiful" || w.text == "beautiful night")
        );
    }

    #[test]
    fn pretty_printed_nested_spans_follow_displayed_spacing() {
        let ttml = r#"<tt><body><div>
            <p begin="1s" end="3s">
                <span begin="1s" end="2s">hello</span>
                <span begin="2s" end="3s">world</span>
            </p>
        </div></body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert_eq!(lyrics.lines[0].text, "hello world");
        assert_eq!(
            lyrics.lines[0].words,
            vec![word(1_000, 2_000, "hello"), word(2_000, 3_000, " world")]
        );
    }

    #[test]
    fn unicode_punctuation_and_preserve_spacing() {
        let ttml = r#"<tt xml:space="preserve"><body><div>
            <p begin="1s" end="4s"><span begin="1s" end="1.6s">café</span>  <span begin="1.6s" end="2.2s">東京</span> <span begin="2.2s" end="2.8s">🎤</span><span begin="2.8s" end="3.4s"> naïve</span></p>
            <p begin="4s" end="6s"><span begin="4s" end="5s">Wait</span>, <span begin="5s" end="6s">what?</span></p>
            <p begin="6s" end="7s"><span begin="6s" end="7s">¿Qué?</span></p>
        </div></body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert_eq!(lyrics.lines[0].text, "café  東京 🎤 naïve");
        assert_eq!(lyrics.lines[0].words[0].text, "café");
        assert_eq!(lyrics.lines[0].words[1].text, "  東京");
        assert_eq!(lyrics.lines[0].words[2].text, " 🎤");
        assert_eq!(lyrics.lines[0].words[3].text, " naïve");
        assert_eq!(lyrics.lines[1].text, "Wait, what?");
        assert_eq!(lyrics.lines[1].words[0].text, "Wait, ");
        assert_eq!(lyrics.lines[1].words[1].text, "what?");
        assert_eq!(lyrics.lines[2].words[0].text, "¿Qué?");
        assert_words_rebuild(&lyrics);
    }

    #[test]
    fn inline_background_vocals_stay_in_document_order() {
        let ttml = r#"<tt><body><div><p begin="1.0s" end="4.0s"><span begin="1.0s" end="1.4s">Hold</span> <span begin="1.4s" end="1.9s">on</span><span ttm:role="x-bg"><span begin="1.5s" end="2.4s"> (yeah)</span></span> <span begin="2.4s" end="3.2s" itunes:vocal="background">tight</span></p></div></body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.lines[0].text, "Hold on (yeah) tight");
        assert_eq!(
            lyrics.lines[0].words,
            vec![
                word(1_000, 1_400, "Hold"),
                word(1_400, 1_900, " on"),
                bg_word(1_500, 2_400, " (yeah)"),
                bg_word(2_400, 3_200, " tight"),
            ]
        );
    }

    #[test]
    fn background_vocal_wrapped_in_a_div_is_still_inline() {
        let ttml = r#"<tt><body><div><p begin="1s" end="3s"><span begin="1s" end="2s">Sing</span><div ttm:role="x-bg"><span begin="1.2s" end="1.8s"> (oh)</span></div></p></div></body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert_eq!(lyrics.lines[0].text, "Sing (oh)");
        assert_eq!(
            lyrics.lines[0].words,
            vec![word(1_000, 2_000, "Sing"), bg_word(1_200, 1_800, " (oh)")]
        );
    }

    #[test]
    fn agent_on_a_line_or_its_div_is_kept() {
        let ttml = r#"<tt><body>
            <div ttm:agent="v1"><p begin="1s" end="2s" ttm:agent="v1">Left</p></div>
            <div ttm:agent="v2"><p begin="2s" end="3s">Right</p></div>
            <div><p begin="3s" end="4s">Still right? no</p></div>
        </body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert_eq!(lyrics.lines[0].agent.as_deref(), Some("v1"));
        assert_eq!(lyrics.lines[1].agent.as_deref(), Some("v2"));
        assert_eq!(lyrics.lines[2].agent, None);
    }

    #[test]
    fn missing_word_end_uses_the_next_begin() {
        let ttml = r#"<tt><body><div><p begin="1s" end="5s"><span begin="1s">One</span> <span begin="2.5s" end="3s">two</span> <span begin="4s">three</span></p></div></body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert_eq!(
            lyrics.lines[0].words,
            vec![
                word(1_000, 2_500, "One"),
                word(2_500, 3_000, " two"),
                word(4_000, 5_000, " three")
            ]
        );
    }

    #[test]
    fn empty_span_text_attribute_is_a_word() {
        let ttml = r#"<tt><body><div><p begin="1s" end="2s"><span begin="1s" end="1.5s" text="Hel"/><span begin="1.5s" end="2s" text="lo &amp; hi"/></p></div></body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert_eq!(lyrics.lines[0].text, "Hello & hi");
        assert_eq!(
            lyrics.lines[0].words,
            vec![word(1_000, 1_500, "Hel"), word(1_500, 2_000, "lo & hi")]
        );
    }

    #[test]
    fn collapsed_double_space_still_rebuilds() {
        let ttml = r#"<tt><body><div><p begin="1s" end="2s"><span begin="1s" end="1.5s">hello</span>   <span begin="1.5s" end="2s">world</span></p></div></body></tt>"#;
        let lyrics = parse_ttml(ttml);
        assert_eq!(lyrics.lines[0].text, "hello world");
        assert_eq!(lyrics.lines[0].words[0].text, "hello");
        assert_eq!(lyrics.lines[0].words[1].text, " world");
    }

    #[test]
    fn lyric_line_words_default_when_absent() {
        let line: LyricLine =
            serde_json::from_str(r#"{"start_ms":1,"end_ms":2,"text":"hi"}"#).unwrap();
        assert!(line.words.is_empty());
        assert_eq!(line.text, "hi");
        let w = word(1, 2, "hi");
        assert_eq!(
            serde_json::from_str::<LyricWord>(&serde_json::to_string(&w).unwrap()).unwrap(),
            w
        );
    }

    fn word(start_ms: u64, end_ms: u64, text: &str) -> LyricWord {
        LyricWord {
            start_ms,
            end_ms,
            text: text.to_string(),
            background: false,
        }
    }

    fn bg_word(start_ms: u64, end_ms: u64, text: &str) -> LyricWord {
        LyricWord {
            background: true,
            ..word(start_ms, end_ms, text)
        }
    }

    fn assert_words_rebuild(lyrics: &Lyrics) {
        for line in &lyrics.lines {
            let joined: String = line.words.iter().map(|w| w.text.as_str()).collect();
            if line.words.is_empty() {
                assert!(joined.is_empty());
            } else {
                assert_eq!(joined, line.text);
            }
        }
    }
}
