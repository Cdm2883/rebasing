//! [`decode_text`](crate::decode_text) for files too large to hold: the same
//! decisions, taken while reading a chunk at a time.

use crate::encoding::{SNIFF_LEN, sniff_utf16};
use encoding_rs::{Decoder, Encoding, UTF_8, UTF_16BE, UTF_16LE};
use std::io::{self, Read};

/// Raw bytes read per step; a step holds this plus its UTF-8 expansion (at most 3x).
const CHUNK: usize = 64 * 1024;

/// The text of a file as UTF-8 bytes, decoded as it is read.
pub struct DecodedReader<R> {
    reader: R,
    decoder: Decoder,
    raw: Vec<u8>,
    /// Decoded bytes of the last step; `out[pos..len]` is unread.
    out: Vec<u8>,
    pos: usize,
    len: usize,
    done: bool,
}

/// Decodes the file `open` reads like [`decode_text`](crate::decode_text) does (BOM, UTF-8 and
/// UTF-16 as detected, other text as `fallback` or else the detected encoding) without holding
/// it: `None` for binary content, else a reader of the text as UTF-8.
///
/// Deciding the encoding of text that is neither BOM-marked nor UTF-8 needs a pass over the whole
/// file before the decoding pass, so `open` gives a fresh reader of the file up to twice.
pub fn decode_stream<R: Read>(
    open: impl FnMut() -> io::Result<R>,
    fallback: Option<&str>,
) -> io::Result<Option<DecodedReader<R>>> {
    decode_stream_in(open, fallback, CHUNK)
}

fn decode_stream_in<R: Read>(
    mut open: impl FnMut() -> io::Result<R>,
    fallback: Option<&str>,
    chunk: usize,
) -> io::Result<Option<DecodedReader<R>>> {
    let Some((detected, bom_len, has_bom)) = detect(&mut open, chunk)? else { return Ok(None) };
    let fallback = fallback.and_then(|label| Encoding::for_label(label.trim().as_bytes()));
    let encoding = match fallback {
        Some(enc)
            if !has_bom && enc != detected && detected != UTF_8 && detected != UTF_16LE && detected != UTF_16BE =>
        {
            enc
        }
        _ => detected,
    };
    let mut reader = open()?;
    io::copy(&mut (&mut reader).take(bom_len as u64), &mut io::sink())?;
    let decoder = encoding.new_decoder_without_bom_handling();
    let out = vec![0; decoder.max_utf8_buffer_length(chunk).unwrap_or(chunk * 3)];
    Ok(Some(DecodedReader { reader, decoder, raw: vec![0; chunk], out, pos: 0, len: 0, done: false }))
}

/// The encoding [`decode`](crate::encoding::decode) finds for the file, its BOM length and
/// whether it has a BOM; `None` for binary content.
fn detect<R: Read>(
    open: &mut impl FnMut() -> io::Result<R>,
    chunk: usize,
) -> io::Result<Option<(&'static Encoding, usize, bool)>> {
    let mut reader = open()?;
    let mut head = vec![0; SNIFF_LEN];
    let n = read_full(&mut reader, &mut head)?;
    head.truncate(n);
    if let Some((enc, bom_len)) = Encoding::for_bom(&head) {
        return Ok(Some((enc, bom_len, true)));
    }
    if head.contains(&0) {
        return Ok(sniff_utf16(&head).map(|enc| (enc, 0, false)));
    }
    let mut detector = chardetng::EncodingDetector::new();
    let mut utf8 = Utf8Check::default();
    detector.feed(&head, false);
    utf8.feed(&head);
    if n == SNIFF_LEN {
        let mut buf = vec![0; chunk];
        loop {
            let n = read_retry(&mut reader, &mut buf)?;
            if n == 0 {
                break;
            }
            detector.feed(&buf[..n], false);
            utf8.feed(&buf[..n]);
        }
    }
    detector.feed(&[], true);
    let encoding = if utf8.is_valid() { UTF_8 } else { detector.guess(None, true) };
    Ok(Some((encoding, 0, false)))
}

/// Reads until `buf` is full or the reader ends.
fn read_full(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match read_retry(reader, &mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

fn read_retry(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match reader.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

/// Checks that bytes fed in pieces form valid UTF-8, as `std::str::from_utf8` does for the whole.
#[derive(Default)]
struct Utf8Check {
    /// The start of a character cut by the end of the previous piece.
    tail: Vec<u8>,
    invalid: bool,
}

impl Utf8Check {
    fn feed(&mut self, mut bytes: &[u8]) {
        if self.invalid {
            return;
        }
        while !self.tail.is_empty() && !bytes.is_empty() {
            self.tail.push(bytes[0]);
            bytes = &bytes[1..];
            match std::str::from_utf8(&self.tail) {
                Ok(_) => self.tail.clear(),
                Err(e) if e.error_len().is_none() => {}
                Err(_) => {
                    self.invalid = true;
                    return;
                }
            }
        }
        if !self.tail.is_empty() {
            return;
        }
        match std::str::from_utf8(bytes) {
            Ok(_) => {}
            Err(e) if e.error_len().is_none() => self.tail.extend_from_slice(&bytes[e.valid_up_to()..]),
            Err(_) => self.invalid = true,
        }
    }

    /// Whether everything fed so far was UTF-8 (a truncated final character is not).
    fn is_valid(&self) -> bool {
        !self.invalid && self.tail.is_empty()
    }
}

impl<R: Read> Read for DecodedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.len {
            if self.done {
                return Ok(0);
            }
            let n = read_retry(&mut self.reader, &mut self.raw)?;
            let last = n == 0;
            let needed = self.decoder.max_utf8_buffer_length(n).unwrap_or(n * 3 + 16);
            if self.out.len() < needed {
                self.out.resize(needed, 0);
            }
            // Malformed input becomes U+FFFD, as in `decode_without_bom_handling`.
            let (_, _, written, _) = self.decoder.decode_to_utf8(&self.raw[..n], &mut self.out, last);
            self.pos = 0;
            self.len = written;
            self.done = last;
        }
        let n = buf.len().min(self.len - self.pos);
        buf[..n].copy_from_slice(&self.out[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

