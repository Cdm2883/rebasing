//! Turns a matched line plus byte ranges into [`LineMatch`]es with UTF-16
//! columns. A very long line is cut into windows: one around its first match
//! and the matches that fit with it, then one around each match left out.

use crate::LineMatch;

/// Lines longer than this (in UTF-16 units) are truncated.
pub(crate) const MAX_LINE_LEN: usize = 500;
/// How much text before the first match a truncated line keeps.
const CONTEXT_BEFORE: usize = 100;

/// Appends the matches of one line to `out`: a single [`LineMatch`], or one per window of a
/// very long line. `line` excludes the line terminator; `ranges` are sorted, non-overlapping
/// byte ranges within `line`.
pub(crate) fn line_matches(line_no: u32, line: &[u8], ranges: &[(usize, usize)], out: &mut Vec<LineMatch>) {
    match std::str::from_utf8(line) {
        Ok(s) => from_str(line_no, s, ranges, out),
        Err(_) => {
            let (s, mapped) = lossy(line, ranges);
            from_str(line_no, &s, &mapped, out)
        }
    }
}

fn from_str(line_no: u32, s: &str, ranges: &[(usize, usize)], out: &mut Vec<LineMatch>) {
    if s.len() <= MAX_LINE_LEN || utf16_len(s.as_bytes()) <= MAX_LINE_LEN {
        out.push(in_window(line_no, s, ranges, (0, s.len()), 0).0);
        return;
    }
    let mut rest = ranges;
    // UTF-16 offset of the previous window's start: counting from the line start for every
    // window is quadratic in the line length.
    let (mut prev_start, mut prev_offset) = (0, 0);
    loop {
        let bounds = window(s, floor_boundary(s, rest.first().map_or(0, |r| r.0.min(s.len()))));
        let text_offset = if bounds.0 >= prev_start {
            prev_offset + utf16_len(&s.as_bytes()[prev_start..bounds.0])
        } else {
            utf16_len(&s.as_bytes()[..bounds.0])
        };
        (prev_start, prev_offset) = (bounds.0, text_offset);
        // Only the ranges starting in the window: `in_window` reserves room for all it is given,
        // and the rest of a long line can hold every match on it.
        let starting = rest.partition_point(|&(a, _)| a <= bounds.1);
        let (m, used) = in_window(line_no, s, &rest[..starting], bounds, text_offset);
        out.push(m);
        rest = &rest[used.max(1)..];
        if rest.is_empty() {
            break;
        }
    }
}

/// The [`LineMatch`] of the text in `bounds` with the leading `ranges` that end inside it (at
/// least the first one, cut to the window), and how many ranges it took. `text_offset` is the
/// UTF-16 length of `s[..start]`.
fn in_window(
    line_no: u32,
    s: &str,
    ranges: &[(usize, usize)],
    (start, end): (usize, usize),
    text_offset: usize,
) -> (LineMatch, usize) {
    let text = &s[start..end];

    let mut out = Vec::with_capacity(ranges.len());
    let (mut pos, mut col) = (start, 0usize);
    let mut used = 0;
    for &(a, b) in ranges {
        if a > end || (a == end && b > a) || (used > 0 && b > end) {
            break;
        }
        used += 1;
        let (a, b) = (floor_boundary(s, a.max(start)), ceil_boundary(s, b.min(end)));
        if a < pos {
            continue;
        }
        col += utf16_len(&s.as_bytes()[pos..a]);
        let col_a = col;
        col += utf16_len(&s.as_bytes()[a..b]);
        pos = b;
        out.push((col_a as u32, col as u32));
    }
    (LineMatch { line: line_no, text: text.to_owned(), ranges: out, text_offset: text_offset as u32 }, used)
}

/// Byte window `[start, end)` of at most `MAX_LINE_LEN` UTF-16 units that
/// starts a little before `first_match`, on char boundaries.
fn window(s: &str, first_match: usize) -> (usize, usize) {
    let mut start = first_match;
    let mut units = 0;
    for (i, ch) in s[..first_match].char_indices().rev() {
        units += ch.len_utf16();
        if units > CONTEXT_BEFORE {
            break;
        }
        start = i;
    }
    let mut end = start;
    let mut units = 0;
    for ch in s[start..].chars() {
        let w = ch.len_utf16();
        if units + w > MAX_LINE_LEN {
            break;
        }
        units += w;
        end += ch.len_utf8();
    }
    // Near the end of the line: use the spare budget for more leading context.
    if end == s.len() {
        for (i, ch) in s[..start].char_indices().rev() {
            let w = ch.len_utf16();
            if units + w > MAX_LINE_LEN {
                break;
            }
            units += w;
            start = i;
        }
    }
    (start, end)
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_boundary(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// UTF-16 length of valid UTF-8: one unit per char, two for 4-byte chars.
#[inline]
pub(crate) fn utf16_len(bytes: &[u8]) -> usize {
    bytes.iter().map(|&b| usize::from((b & 0xC0) != 0x80) + usize::from(b >= 0xF0)).sum()
}

/// Lossy UTF-8 conversion (as `String::from_utf8_lossy`) that remaps byte
/// ranges into the converted string.
fn lossy(line: &[u8], ranges: &[(usize, usize)]) -> (String, Vec<(usize, usize)>) {
    // (orig start, new start, valid len, invalid len) per chunk.
    let mut chunks = Vec::new();
    let mut out = String::with_capacity(line.len() + 8);
    let mut orig = 0;
    for chunk in line.utf8_chunks() {
        let (valid, invalid) = (chunk.valid(), chunk.invalid());
        chunks.push((orig, out.len(), valid.len(), invalid.len()));
        out.push_str(valid);
        if !invalid.is_empty() {
            out.push(char::REPLACEMENT_CHARACTER);
        }
        orig += valid.len() + invalid.len();
    }
    let map = |off: usize, is_end: bool| -> usize {
        for &(o, n, v, inv) in &chunks {
            if off <= o + v {
                return n + off.saturating_sub(o);
            }
            if off < o + v + inv {
                let replacement = char::REPLACEMENT_CHARACTER.len_utf8();
                return n + v + if is_end { replacement } else { 0 };
            }
        }
        out.len()
    };
    let mapped = ranges.iter().map(|&(a, b)| (map(a, false), map(b, true).max(map(a, false)))).collect();
    (out, mapped)
}

