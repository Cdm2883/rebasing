//! Rope-backed text documents.
//!
//! The backend keeps the authoritative copy of every open document. The UI
//! sends CodeMirror change sets tagged with the version they were made
//! against; [`Document::apply`] rejects stale ones with `ErrorKind::OutOfSync`
//! so the UI can resync. All public coordinates are UTF-16 (see `ide-core::text`).
//!
//! Internally text is always `\n`-normalized, so `\n` is the only line break the
//! rope knows about; this matches CodeMirror (which splits on `\r\n`, `\r`, `\n`
//! and stores lines without separators) and LSP.

use ide_core::error::ErrorKind;
use ide_core::{ChangeSet, IdeError, IdeResult, Pos, Range, TextChange, TextEdit};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::borrow::Cow;
use std::time::{Duration, Instant};

pub use ropey;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
    Cr,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
            Self::Cr => "\r",
        }
    }

    /// The serialized form (`serde(rename_all = "camelCase")`) the frontend's `LineEnding` uses.
    pub fn name(self) -> &'static str {
        match self {
            Self::Lf => "lf",
            Self::CrLf => "crLf",
            Self::Cr => "cr",
        }
    }

    /// The dominant line ending of `text`; ties and text without any line
    /// break resolve to [`LineEnding::Lf`].
    pub fn detect(text: &str) -> Self {
        // Without `\r` both other counts are zero and `Lf` wins outright.
        if !text.contains('\r') {
            return Self::Lf;
        }
        let (mut lf, mut crlf, mut cr) = (0usize, 0usize, 0usize);
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\n' => lf += 1,
                b'\r' => {
                    if bytes.get(i + 1) == Some(&b'\n') {
                        crlf += 1;
                        i += 1;
                    } else {
                        cr += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        if lf >= crlf && lf >= cr {
            Self::Lf
        } else if crlf >= cr {
            Self::CrLf
        } else {
            Self::Cr
        }
    }
}

/// How long [`Document::diff`] may look for separate regions, so a reload never stalls on a huge file.
pub const DIFF_BUDGET: Duration = Duration::from_millis(50);

type LineRange = std::ops::Range<usize>;

/// Byte lengths of the common prefix and suffix; they never overlap. Compared
/// byte-wise (equal bytes imply equal chars) so the scan vectorizes, with the
/// ends backed off to char boundaries.
fn common_ends(a: &str, b: &str) -> (usize, usize) {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let mut prefix = ab.iter().zip(bb).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let limit = ab.len().min(bb.len()) - prefix;
    let mut suffix = ab.iter().rev().zip(bb.iter().rev()).take(limit).take_while(|(x, y)| x == y).count();
    while suffix > 0 && !a.is_char_boundary(a.len() - suffix) {
        suffix -= 1;
    }
    (prefix, suffix)
}

/// [`common_ends`] of the rope's text and `b`, walking the rope's chunks instead
/// of copying it: whole chunks compare as slices, bytes only around the mismatch.
fn rope_common_ends(rope: &ropey::Rope, b: &str) -> (usize, usize) {
    let bb = b.as_bytes();
    let mut prefix = 0;
    for chunk in rope.chunks() {
        let n = common_prefix_len(chunk.as_bytes(), &bb[prefix..]);
        prefix += n;
        if n < chunk.len() {
            break;
        }
    }
    prefix = rope.char_to_byte(rope.byte_to_char(prefix));
    let len = rope.len_bytes();
    let limit = len.min(bb.len()) - prefix;
    let mut suffix = 0;
    let mut chunks = rope.chunks_at_byte(len).0.reversed();
    while suffix < limit {
        let Some(chunk) = chunks.next() else { break };
        let n = common_suffix_len(chunk.as_bytes(), &bb[..bb.len() - suffix]).min(limit - suffix);
        suffix += n;
        if n < chunk.len() {
            break;
        }
    }
    let ch = rope.byte_to_char(len - suffix);
    if rope.char_to_byte(ch) < len - suffix {
        suffix = len - rope.char_to_byte(ch + 1);
    }
    (prefix, suffix)
}

fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    if a[..n] == b[..n] {
        return n;
    }
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

fn common_suffix_len(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    if a[a.len() - n..] == b[b.len() - n..] {
        return n;
    }
    a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count()
}

/// Byte offset of each line, then the total length.
fn line_starts(lines: &[&str]) -> Vec<usize> {
    let mut at = 0;
    let mut starts = vec![0];
    starts.extend(lines.iter().map(|line| {
        at += line.len();
        at
    }));
    starts
}

fn utf16_len(text: &str) -> u32 {
    let bytes = text.as_bytes();
    if bytes.is_ascii() {
        return bytes.len() as u32;
    }
    // One unit per char (each starts with a non-continuation byte), two for
    // 4-byte chars; byte classification vectorizes, unlike decoding `chars()`.
    bytes.iter().map(|&b| u32::from((b & 0xC0) != 0x80) + u32::from(b >= 0xF0)).sum()
}

/// Converts `\r\n` and lone `\r` to `\n`. Borrows when there is nothing to do.
pub fn normalize_line_endings(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// An incremental change in LSP form, produced while applying a [`ChangeSet`]
/// so a language server can forward `textDocument/didChange` without re-diffing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedChange {
    /// Range in the document *as it was immediately before this change*.
    pub range: Range,
    pub text: String,
}

/// A point in byte coordinates: 0-based row and byte column within the row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BytePoint {
    pub row: usize,
    pub col: usize,
}

/// One change in byte coordinates of the `\n`-normalized text, in the same
/// sequential order as [`AppliedChange`]; maps 1:1 onto tree-sitter's `InputEdit`
/// so syntax trees can be re-parsed incrementally.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ByteEdit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start: BytePoint,
    pub old_end: BytePoint,
    pub new_end: BytePoint,
}

/// Text normalized to `\n` line endings internally; the original line ending is
/// remembered and restored on save.
#[derive(Clone, Debug)]
pub struct Document {
    rope: ropey::Rope,
    version: u32,
    line_ending: LineEnding,
}

impl Document {
    /// Builds a document from text with any line endings; detects and normalizes them.
    pub fn new(text: &str) -> Self {
        // One `\r` scan decides both: LF text needs no normalization pass.
        let (line_ending, rope) = if text.contains('\r') {
            (LineEnding::detect(text), ropey::Rope::from_str(&normalize_line_endings(text)))
        } else {
            (LineEnding::Lf, ropey::Rope::from_str(text))
        };
        Self { rope, version: 0, line_ending }
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn set_line_ending(&mut self, le: LineEnding) {
        self.line_ending = le;
    }

    /// Normalized text (`\n`).
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// Text with the document's original line endings, for writing to disk.
    pub fn text_for_save(&self) -> String {
        if self.line_ending == LineEnding::Lf {
            return self.text();
        }
        let sep = self.line_ending.as_str();
        let mut out = String::with_capacity(self.rope.len_bytes() + self.rope.len_lines());
        for chunk in self.rope.chunks() {
            let mut rest = chunk;
            while let Some(i) = rest.find('\n') {
                out.push_str(&rest[..i]);
                out.push_str(sep);
                rest = &rest[i + 1..];
            }
            out.push_str(rest);
        }
        out
    }

    /// Whether both documents hold the same (normalized) text.
    pub fn same_text(&self, other: &Document) -> bool {
        self.rope == other.rope
    }

    pub fn len_utf16(&self) -> u32 {
        self.rope.len_utf16_cu() as u32
    }

    pub fn line_count(&self) -> u32 {
        self.rope.len_lines() as u32
    }

    /// Line text without the trailing newline.
    pub fn line(&self, line: u32) -> Option<String> {
        let slice = self.rope.get_line(line as usize)?;
        let mut s = slice.to_string();
        if s.ends_with('\n') {
            s.pop();
        }
        Some(s)
    }

    /// Text between two UTF-16 offsets (clamped, rounded down to char boundaries).
    pub fn slice(&self, from: u32, to: u32) -> String {
        let a = self.utf16_to_char(from);
        let b = self.utf16_to_char(to).max(a);
        self.rope.slice(a..b).to_string()
    }

    /// Applies a change set made against `base_version`; bumps the version.
    ///
    /// Changes must be sorted and non-overlapping, in UTF-16 offsets of the
    /// document before the change set. The result lists the same changes in
    /// sequential (LSP `didChange`) form; no-op changes are omitted. The
    /// document is left untouched when an error is returned.
    pub fn apply(&mut self, base_version: u32, changes: &ChangeSet) -> IdeResult<Vec<AppliedChange>> {
        self.apply_detailed(base_version, changes).map(|(applied, _)| applied)
    }

    /// [`Document::apply`] that also reports every change in byte coordinates.
    pub fn apply_detailed(
        &mut self,
        base_version: u32,
        changes: &ChangeSet,
    ) -> IdeResult<(Vec<AppliedChange>, Vec<ByteEdit>)> {
        if base_version != self.version {
            return Err(IdeError::new(
                ErrorKind::OutOfSync,
                format!("change made against version {base_version}, document is at {}", self.version),
            ));
        }
        let len = self.len_utf16();
        let mut prev_to = 0u32;
        for (i, c) in changes.changes.iter().enumerate() {
            if c.from > c.to || c.to > len {
                return Err(IdeError::invalid(format!(
                    "change {i} [{}, {}) is out of range (document length {len})",
                    c.from, c.to
                )));
            }
            if c.from < prev_to {
                return Err(IdeError::invalid(format!("change {i} overlaps or precedes the previous change")));
            }
            prev_to = c.to;
        }

        // Resolve against the original rope before mutating anything.
        let resolved: Vec<(usize, usize, Cow<'_, str>)> = changes
            .changes
            .iter()
            .map(|c| {
                let from = self.utf16_to_char(c.from);
                let to = self.utf16_to_char(c.to).max(from);
                (from, to, normalize_line_endings(&c.insert))
            })
            .collect();

        let mut applied = Vec::with_capacity(resolved.len());
        let mut bytes = Vec::with_capacity(resolved.len());
        let mut delta: isize = 0;
        for (from, to, insert) in resolved {
            if from == to && insert.is_empty() {
                continue;
            }
            let from = (from as isize + delta) as usize;
            let to = (to as isize + delta) as usize;
            let range = Range::new(self.char_to_pos(from), self.char_to_pos(to));
            let (start_byte, start) = self.char_to_byte_point(from);
            let (old_end_byte, old_end) = self.char_to_byte_point(to);
            let new_end = match insert.rfind('\n') {
                Some(i) => BytePoint { row: start.row + insert.matches('\n').count(), col: insert.len() - i - 1 },
                None => BytePoint { row: start.row, col: start.col + insert.len() },
            };
            bytes.push(ByteEdit {
                start_byte,
                old_end_byte,
                new_end_byte: start_byte + insert.len(),
                start,
                old_end,
                new_end,
            });
            if to > from {
                self.rope.remove(from..to);
            }
            if !insert.is_empty() {
                self.rope.insert(from, &insert);
            }
            delta += insert.chars().count() as isize - (to - from) as isize;
            applied.push(AppliedChange { range, text: insert.into_owned() });
        }
        self.version = self.version.wrapping_add(1);
        Ok((applied, bytes))
    }

    /// Applies line/column edits (formatting, refactoring); returns the equivalent
    /// change set so it can be pushed to the UI as `IdeEvent::DocPatched`.
    ///
    /// Edit ranges refer to the current document and may come in any order;
    /// inserts at the same position keep their relative order. Overlapping
    /// edits are rejected. Bumps the version by one.
    pub fn apply_edits(&mut self, edits: &[TextEdit]) -> IdeResult<(ChangeSet, Vec<AppliedChange>)> {
        self.apply_edits_detailed(edits).map(|(cs, applied, _)| (cs, applied))
    }

    /// [`Document::apply_edits`] that also reports every change in byte coordinates.
    pub fn apply_edits_detailed(
        &mut self,
        edits: &[TextEdit],
    ) -> IdeResult<(ChangeSet, Vec<AppliedChange>, Vec<ByteEdit>)> {
        let mut items = Vec::with_capacity(edits.len());
        for (i, e) in edits.iter().enumerate() {
            if e.range.start > e.range.end {
                return Err(IdeError::invalid(format!("edit {i} has an inverted range")));
            }
            let from = self.pos_to_offset(e.range.start);
            let to = self.pos_to_offset(e.range.end);
            items.push((from, to, i));
        }
        items.sort_unstable_by_key(|&(from, to, i)| (from, to, i));
        let mut changes = Vec::with_capacity(items.len());
        let mut prev_to = 0u32;
        for &(from, to, i) in &items {
            if from < prev_to {
                return Err(IdeError::invalid(format!("edit {i} overlaps another edit")));
            }
            prev_to = to;
            let insert = normalize_line_endings(&edits[i].new_text);
            if from == to && insert.is_empty() {
                continue;
            }
            changes.push(TextChange { from, to, insert: insert.into_owned() });
        }
        let cs = ChangeSet { changes };
        let (applied, bytes) = self.apply_detailed(self.version, &cs)?;
        Ok((cs, applied, bytes))
    }

    /// Replaces the whole content (reload from disk), returning a minimal change set.
    ///
    /// The version is bumped only when the text actually changes (i.e. when the
    /// returned change set is non-empty). Line endings of `text` are normalized;
    /// the document's [`LineEnding`] is not changed.
    pub fn replace_all(&mut self, text: &str) -> ChangeSet {
        let cs = self.diff(text);
        if !cs.changes.is_empty() {
            self.apply(self.version, &cs).expect("diff produces a valid change set");
        }
        cs
    }

    /// The change set turning the current text into `text` (after line-ending
    /// normalization), one change per changed region. Empty when equal. A single change
    /// spanning two distant edits would drag the editor's caret and view to the first one.
    pub fn diff(&self, text: &str) -> ChangeSet {
        self.diff_until(text, Instant::now() + DIFF_BUDGET)
    }

    /// Past `deadline` the regions get coarser, never wrong.
    fn diff_until(&self, text: &str, deadline: Instant) -> ChangeSet {
        let new = normalize_line_endings(text);
        let (prefix, suffix) = rope_common_ends(&self.rope, &new);
        let old_rest = String::from(self.rope.byte_slice(prefix..self.rope.len_bytes() - suffix));
        let new_rest = &new[prefix..new.len() - suffix];

        let old_lines: Vec<&str> = old_rest.split_inclusive('\n').collect();
        let new_lines: Vec<&str> = new_rest.split_inclusive('\n').collect();
        let old_starts = line_starts(&old_lines);
        let new_starts = line_starts(&new_lines);

        let mut changes = Vec::new();
        let mut utf16_at = self.byte_to_offset(prefix);
        let mut old_at = 0;
        let mut region: Option<(LineRange, LineRange)> = None;
        let ops =
            similar::capture_diff_slices_deadline(similar::Algorithm::Myers, &old_lines, &new_lines, Some(deadline));
        let mut flush = |region: Option<(LineRange, LineRange)>| {
            let Some((old_range, new_range)) = region else { return };
            let region_old = &old_rest[old_starts[old_range.start]..old_starts[old_range.end]];
            let region_new = &new_rest[new_starts[new_range.start]..new_starts[new_range.end]];
            let (head, tail) = common_ends(region_old, region_new);
            let start = old_starts[old_range.start] + head;
            let end = old_starts[old_range.end] - tail;
            let from = utf16_at + utf16_len(&old_rest[old_at..start]);
            let to = from + utf16_len(&old_rest[start..end]);
            changes.push(TextChange { from, to, insert: region_new[head..region_new.len() - tail].to_owned() });
            utf16_at = to;
            old_at = end;
        };
        // Positions come from the lengths: `similar` can report a stale start for the empty
        // side of an op (an insert after an equal run still names the run's first old line).
        let (mut old_line, mut new_line) = (0, 0);
        for op in ops {
            let old_end = old_line + op.old_range().len();
            let new_end = new_line + op.new_range().len();
            if op.tag() == similar::DiffTag::Equal {
                flush(region.take());
            } else {
                region = Some(match region.take() {
                    Some((o, n)) => (o.start..old_end, n.start..new_end),
                    None => (old_line..old_end, new_line..new_end),
                });
            }
            (old_line, new_line) = (old_end, new_end);
        }
        flush(region);
        ChangeSet { changes }
    }

    // ---- coordinate conversion (UTF-16 offset ⇄ Pos ⇄ byte offset) ----
    //
    // All conversions clamp out-of-range input to the document and round
    // positions inside a surrogate pair / multi-byte char down to its start.

    pub fn offset_to_pos(&self, offset: u32) -> Pos {
        self.char_to_pos(self.utf16_to_char(offset))
    }
    pub fn pos_to_offset(&self, pos: Pos) -> u32 {
        self.rope.char_to_utf16_cu(self.pos_to_char(pos)) as u32
    }
    pub fn byte_to_pos(&self, byte: usize) -> Pos {
        let byte = byte.min(self.rope.len_bytes());
        self.char_to_pos(self.rope.byte_to_char(byte))
    }
    pub fn pos_to_byte(&self, pos: Pos) -> usize {
        self.rope.char_to_byte(self.pos_to_char(pos))
    }
    /// UTF-16 offset → byte offset.
    pub fn offset_to_byte(&self, offset: u32) -> usize {
        self.rope.char_to_byte(self.utf16_to_char(offset))
    }
    /// Byte offset → UTF-16 offset.
    pub fn byte_to_offset(&self, byte: usize) -> u32 {
        let byte = byte.min(self.rope.len_bytes());
        self.rope.char_to_utf16_cu(self.rope.byte_to_char(byte)) as u32
    }
    pub fn rope(&self) -> &ropey::Rope {
        &self.rope
    }

    fn utf16_to_char(&self, offset: u32) -> usize {
        let offset = (offset as usize).min(self.rope.len_utf16_cu());
        self.rope.utf16_cu_to_char(offset)
    }

    fn char_to_byte_point(&self, ch: usize) -> (usize, BytePoint) {
        let byte = self.rope.char_to_byte(ch);
        let row = self.rope.char_to_line(ch);
        (byte, BytePoint { row, col: byte - self.rope.line_to_byte(row) })
    }

    fn char_to_pos(&self, ch: usize) -> Pos {
        let line = self.rope.char_to_line(ch);
        let line_start = self.rope.line_to_char(line);
        let col = self.rope.char_to_utf16_cu(ch) - self.rope.char_to_utf16_cu(line_start);
        Pos::new(line as u32, col as u32)
    }

    fn pos_to_char(&self, pos: Pos) -> usize {
        let line = pos.line as usize;
        if line >= self.rope.len_lines() {
            return self.rope.len_chars();
        }
        let start = self.rope.line_to_char(line);
        let end = if line + 1 < self.rope.len_lines() {
            self.rope.line_to_char(line + 1) - 1 // exclude the `\n`
        } else {
            self.rope.len_chars()
        };
        let start16 = self.rope.char_to_utf16_cu(start);
        let end16 = self.rope.char_to_utf16_cu(end);
        let target = (start16 + pos.col as usize).min(end16);
        self.rope.utf16_cu_to_char(target)
    }
}

