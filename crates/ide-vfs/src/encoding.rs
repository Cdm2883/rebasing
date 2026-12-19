//! Text decoding / encoding with BOM and charset detection, and atomic writes.

use crate::{LoadedText, mtime_ms};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use ide_core::{IdeError, IdeResult};
use std::fs;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// Default size limit for callers loading text without project editor settings.
pub const LARGE_FILE_THRESHOLD: u64 = 5 * 1024 * 1024;
/// Files above this size open read-only.
pub const READ_ONLY_THRESHOLD: u64 = 50 * 1024 * 1024;
/// Files above this size are refused outright to protect memory.
pub const MAX_OPEN_SIZE: u64 = 512 * 1024 * 1024;
/// How much of a file the binary / UTF-16 heuristics look at.
pub(crate) const SNIFF_LEN: usize = 8 * 1024;

pub(crate) fn encoding_label(enc: &'static Encoding) -> String {
    enc.name().to_ascii_lowercase()
}

fn unicode_escape(text: &str) -> Option<u16> {
    let digits = text.strip_prefix("\\u")?.as_bytes().get(..4)?;
    digits.iter().try_fold(0u16, |n, b| Some(n * 16 + (*b as char).to_digit(16)? as u16))
}

fn unicode_character(text: &str) -> Option<(char, usize)> {
    let unit = unicode_escape(text)?;
    if (0xD800..=0xDBFF).contains(&unit) {
        let low = unicode_escape(&text[6..]).filter(|low| (0xDC00..=0xDFFF).contains(low))?;
        char::from_u32(0x10000 + ((unit as u32 - 0xD800) << 10) + low as u32 - 0xDC00).map(|c| (c, 12))
    } else {
        // A decoded line terminator would save as a real line break and split the property.
        char::from_u32(unit as u32).filter(|c| !matches!(c, '\n' | '\r')).map(|c| (c, 6))
    }
}

/// Decodes eligible Java properties Unicode escapes once. Backslash pairs,
/// malformed escapes and unpaired surrogates retain their literal spelling.
pub fn decode_properties_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if rest.starts_with("\\\\") {
            out.push_str("\\\\");
            rest = &rest[2..];
            continue;
        }
        if let Some((c, len)) = unicode_character(rest) {
            out.push(c);
            rest = &rest[len..];
            continue;
        }
        let c = rest.chars().next().expect("nonempty");
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Serializes displayed properties text as ASCII, using uppercase UTF-16 units.
/// Existing ASCII Unicode escapes retain their spelling and meaning on disk.
pub fn encode_properties_ascii(text: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if c == '\\' {
            if rest.starts_with('\\') {
                out.push_str("\\\\");
                rest = &rest[1..];
            } else if rest.chars().next().is_some_and(|next| !next.is_ascii()) {
                // Keep a literal backslash from swallowing a generated escape.
                out.push_str("\\u005C");
            } else {
                out.push(c);
            }
        } else if c.is_ascii() && c != '\0' {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(out, "\\u{unit:04X}").expect("write to string");
            }
        }
    }
    out
}

/// Preserve an ASCII file's exact escape spelling when edits were undone or
/// replaced with identical displayed text. Otherwise serialize the new buffer.
pub fn save_properties_text(path: &Path, text: &str) -> IdeResult<(f64, Vec<u8>)> {
    if let Ok(bytes) = fs::read(path)
        && bytes.is_ascii()
        && decode_properties_escapes(std::str::from_utf8(&bytes).expect("ASCII")) == text
    {
        return Ok((mtime_ms(&fs::metadata(path)?), bytes));
    }
    let bytes = encode_properties_ascii(text).into_bytes();
    Ok((save_file(path, &bytes)?, bytes))
}

/// Detects BOM-less UTF-16 from the distribution of NUL bytes in mostly-ASCII text.
pub(crate) fn sniff_utf16(sample: &[u8]) -> Option<&'static Encoding> {
    if sample.len() < 4 {
        return None;
    }
    let pairs = sample.len() / 2;
    let (mut even, mut odd) = (0usize, 0usize);
    for (i, b) in sample[..pairs * 2].iter().enumerate() {
        if *b == 0 {
            if i % 2 == 0 {
                even += 1;
            } else {
                odd += 1;
            }
        }
    }
    // ASCII-heavy UTF-16: most high bytes are zero, low bytes essentially never are.
    let threshold = pairs * 3 / 5;
    if odd >= threshold && even * 50 <= pairs {
        Some(UTF_16LE)
    } else if even >= threshold && odd * 50 <= pairs {
        Some(UTF_16BE)
    } else {
        None
    }
}

/// Whether a file's head (first [`SNIFF_LEN`] bytes) marks it as binary: the
/// same decision [`decode`] makes, without decoding.
pub(crate) fn looks_binary(head: &[u8]) -> bool {
    let sample = &head[..head.len().min(SNIFF_LEN)];
    Encoding::for_bom(sample).is_none() && sample.contains(&0) && sniff_utf16(sample).is_none()
}

/// Decodes file bytes: `(text, encoding, has_bom, binary)`. Valid UTF-8 is
/// taken over without copying.
pub(crate) fn decode_owned(bytes: Vec<u8>) -> (String, &'static Encoding, bool, bool) {
    if Encoding::for_bom(&bytes).is_none() && !bytes[..bytes.len().min(SNIFF_LEN)].contains(&0) {
        match String::from_utf8(bytes) {
            Ok(text) => return (text, UTF_8, false, false),
            Err(e) => return decode(e.as_bytes()),
        }
    }
    decode(&bytes)
}

/// Decodes file bytes: `(text, encoding, has_bom, binary)`.
pub(crate) fn decode(bytes: &[u8]) -> (String, &'static Encoding, bool, bool) {
    if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
        let (text, _) = enc.decode_without_bom_handling(&bytes[bom_len..]);
        return (text.into_owned(), enc, true, false);
    }
    let sample = &bytes[..bytes.len().min(SNIFF_LEN)];
    if sample.contains(&0) {
        return match sniff_utf16(sample) {
            Some(enc) => {
                let (text, _) = enc.decode_without_bom_handling(bytes);
                (text.into_owned(), enc, false, false)
            }
            None => (String::new(), UTF_8, false, true),
        };
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return (text.to_owned(), UTF_8, false, false);
    }
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(bytes, true);
    let enc = detector.guess(None, true);
    let (text, _) = enc.decode_without_bom_handling(bytes);
    (text.into_owned(), enc, false, false)
}

/// The configured encoding of a file. It decodes text that is neither valid UTF-8 nor
/// marked by a BOM and, when `ascii` is set, also labels plain ASCII text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fallback<'a> {
    pub encoding: &'a str,
    pub ascii: bool,
}

pub(crate) enum Resolution {
    Keep,
    /// Plain ASCII reads the same in the configured encoding: only the label changes.
    Relabel(&'static Encoding),
    Redecode(&'static Encoding),
}

/// How decoded text meets the configured encoding; see [`Fallback`].
pub(crate) fn resolve(
    text: &str,
    detected: &'static Encoding,
    has_bom: bool,
    binary: bool,
    fallback: Option<Fallback<'_>>,
) -> Resolution {
    let Some((fallback, ascii)) =
        fallback.and_then(|f| Some((Encoding::for_label(f.encoding.trim().as_bytes())?, f.ascii)))
    else {
        return Resolution::Keep;
    };
    if binary || has_bom || fallback == detected || detected == UTF_16LE || detected == UTF_16BE {
        Resolution::Keep
    } else if detected != UTF_8 {
        Resolution::Redecode(fallback)
    } else if ascii && fallback.is_ascii_compatible() && text.is_ascii() {
        Resolution::Relabel(fallback)
    } else {
        Resolution::Keep
    }
}

/// Bytes of a file inside an archive (size-checked) and the archive's mtime.
fn archive_bytes(path: &Path) -> IdeResult<Option<(Vec<u8>, f64)>> {
    let Some((archive, entry)) = crate::split_archive_path(path) else { return Ok(None) };
    let (size, _) = crate::archive::entry_size(&archive, &entry)?;
    if size > MAX_OPEN_SIZE {
        return Err(IdeError::invalid(format!(
            "{} is too large to open ({} MiB)",
            path.display(),
            size / (1024 * 1024)
        )));
    }
    crate::read_archive_entry(&archive, &entry).map(Some)
}

fn source_bytes(path: &Path) -> IdeResult<(Vec<u8>, f64)> {
    if let Some(entry) = archive_bytes(path)? {
        return Ok(entry);
    }
    let meta = fs::metadata(path)?;
    if meta.is_dir() {
        return Err(IdeError::invalid(format!("{} is a directory", path.display())));
    }
    if meta.len() > MAX_OPEN_SIZE {
        return Err(IdeError::invalid(format!(
            "{} is too large to open ({} MiB)",
            path.display(),
            meta.len() / (1024 * 1024)
        )));
    }
    Ok((fs::read(path)?, mtime_ms(&meta)))
}

pub(crate) fn load_text(path: &Path) -> IdeResult<LoadedText> {
    let (bytes, mtime_ms) = source_bytes(path)?;
    let len = bytes.len() as u64;
    let (text, enc, has_bom, binary) = decode_owned(bytes);
    Ok(LoadedText {
        source_bytes: len,
        text,
        encoding: encoding_label(enc),
        has_bom,
        binary,
        large: len > LARGE_FILE_THRESHOLD,
        too_large: len > READ_ONLY_THRESHOLD,
        mtime_ms,
    })
}

/// Bounded disk snapshots for background consumers that share editor decoding.
pub(crate) fn load_text_bounded(
    path: &Path,
    fallback: Option<Fallback<'_>>,
    max_bytes: usize,
) -> IdeResult<LoadedText> {
    use std::io::Read;
    let regular = |meta: &fs::Metadata| meta.is_file() && meta.len() <= max_bytes as u64;
    if !regular(&fs::metadata(path)?) {
        return Err(IdeError::invalid("document is too large or is not a regular file"));
    }
    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    if !regular(&meta) {
        return Err(IdeError::invalid("document is too large or is not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(IdeError::invalid("document is too large"));
    }
    let len = bytes.len() as u64;
    let (mut text, mut enc, has_bom, binary) = decode(&bytes);
    match resolve(&text, enc, has_bom, binary, fallback) {
        Resolution::Keep => {}
        Resolution::Relabel(fallback) => enc = fallback,
        Resolution::Redecode(fallback) => {
            text = fallback.decode_without_bom_handling(&bytes).0.into_owned();
            enc = fallback;
        }
    }
    if text.len() > max_bytes {
        return Err(IdeError::invalid("decoded document is too large"));
    }
    Ok(LoadedText {
        source_bytes: len,
        text,
        encoding: encoding_label(enc),
        has_bom,
        binary,
        large: len > LARGE_FILE_THRESHOLD,
        too_large: len > READ_ONLY_THRESHOLD,
        mtime_ms: mtime_ms(&meta),
    })
}

/// Loads `path` decoded as `encoding` (a WHATWG label) instead of detecting it
/// ("Reload with Encoding"). A matching BOM is stripped and reported.
pub(crate) fn load_text_as(path: &Path, encoding: &str) -> IdeResult<LoadedText> {
    let enc = Encoding::for_label(encoding.trim().as_bytes())
        .ok_or_else(|| IdeError::invalid(format!("unknown encoding {encoding:?}")))?;
    let (bytes, mtime_ms) = source_bytes(path)?;
    let len = bytes.len() as u64;
    let (body, has_bom) = match Encoding::for_bom(&bytes) {
        Some((bom_enc, len)) if bom_enc == enc => (&bytes[len..], true),
        _ => (&bytes[..], false),
    };
    let (text, _) = enc.decode_without_bom_handling(body);
    Ok(LoadedText {
        text: text.into_owned(),
        source_bytes: len,
        encoding: encoding_label(enc),
        has_bom,
        binary: false,
        large: len > LARGE_FILE_THRESHOLD,
        too_large: len > READ_ONLY_THRESHOLD,
        mtime_ms,
    })
}

/// Encodes `text` to bytes in `encoding` (a WHATWG label). Fails rather than
/// silently substituting characters the encoding cannot represent.
pub fn encode(text: &str, encoding: &str, has_bom: bool) -> IdeResult<Vec<u8>> {
    let enc = Encoding::for_label(encoding.trim().as_bytes())
        .ok_or_else(|| IdeError::invalid(format!("unknown encoding {encoding:?}")))?;
    let mut out = Vec::with_capacity(text.len() + 3);
    if enc == UTF_16LE || enc == UTF_16BE {
        let le = enc == UTF_16LE;
        if has_bom {
            out.extend_from_slice(if le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
        }
        for unit in text.encode_utf16() {
            out.extend_from_slice(&if le { unit.to_le_bytes() } else { unit.to_be_bytes() });
        }
        return Ok(out);
    }
    if enc == UTF_8 {
        if has_bom {
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        }
        out.extend_from_slice(text.as_bytes());
        return Ok(out);
    }
    let (bytes, _, had_errors) = enc.encode(text);
    if had_errors {
        let bad = text
            .chars()
            .find(|c| {
                let mut buf = [0u8; 4];
                enc.encode(c.encode_utf8(&mut buf)).2
            })
            .map(|c| format!(" (e.g. {c:?})"))
            .unwrap_or_default();
        return Err(IdeError::invalid(format!("text contains characters not representable in {}{bad}", enc.name())));
    }
    Ok(bytes.into_owned())
}

static TMP_COUNTER: AtomicU32 = AtomicU32::new(0);
const TMP_MARKER: &str = ".openidea-tmp-";

fn temp_path_for(target: &Path) -> PathBuf {
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".{name}{TMP_MARKER}{}-{n}", std::process::id()))
}

/// Whether `path` is one of `write_atomic`'s short-lived temp files.
pub(crate) fn is_atomic_temp(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.') && n.contains(TMP_MARKER))
}

/// `sync_all` failures that mean "this filesystem cannot fsync at all", not that
/// the data was lost: ENOTTY (`os error 25`, virtio-fs on macOS VMs answering
/// F_FULLFSYNC/fsync with "Inappropriate ioctl for device") and EINVAL (some
/// network filesystems). Other errors keep failing the write.
fn sync_error_is_tolerable(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::InvalidInput {
        return true;
    }
    // EINVAL is already covered by InvalidInput; ENOTTY has no ErrorKind of its own.
    #[cfg(unix)]
    return e.raw_os_error() == Some(25);
    #[cfg(not(unix))]
    false
}

/// On Windows a file can't be replaced while another process has it open without
/// delete sharing: an antivirus or indexer scan, a sync client, a program reading
/// its config. Those let go within moments, so the replacing rename is retried briefly.
const RENAME_ATTEMPTS: u32 = 10;
const RENAME_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

/// Access denied (os error 5), sharing and lock violations (32, 33) on Windows.
fn held_by_another_process(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

fn retrying(
    attempts: u32,
    pause: std::time::Duration,
    transient: impl Fn(&std::io::Error) -> bool,
    mut op: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<()> {
    for _ in 1..attempts {
        match op() {
            Err(e) if transient(&e) => std::thread::sleep(pause),
            r => return r,
        }
    }
    op()
}

/// Writes `bytes` to `path` atomically: temp file in the same directory, fsync,
/// rename over the target. Preserves the permissions of an existing file and
/// writes through symlinks. Falls back to an in-place write when the directory
/// does not allow creating files. Returns the new mtime in ms.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> IdeResult<f64> {
    write_atomic_impl(path, bytes, true, false, true)
}

/// [`write_atomic`] without the fsync: the rename still makes the write atomic, but a
/// crash can lose the new content or leave it short. For writes the caller remembers as
/// unsynced and flushes before they become the only copy of something.
pub fn write_atomic_unsynced(path: &Path, bytes: &[u8]) -> IdeResult<f64> {
    write_atomic_impl(path, bytes, true, false, false)
}

/// `sync_all` on an existing file, with the tolerable-filesystem handling of [`write_atomic`].
pub fn sync_file(path: &Path) -> IdeResult<()> {
    // Windows flushes a file (`FlushFileBuffers`) only through a handle with write access.
    let file = fs::OpenOptions::new().read(true).write(cfg!(windows)).open(path)?;
    sync(&file, path)?;
    Ok(())
}

/// Replaces a file atomically without falling back to truncating it in place.
/// Preserves existing permissions and writes through symlinks; if a sibling
/// temporary file cannot be created, leaves the existing file untouched.
pub fn write_atomic_strict(path: &Path, bytes: &[u8]) -> IdeResult<f64> {
    write_atomic_impl(path, bytes, false, false, true)
}

/// Atomically creates/replaces a private file, owner-only from creation.
/// The parent must be a private directory (including an inheritable owner ACL
/// on Windows). Existing Unix permissions are restricted to the owner.
pub fn write_atomic_private(path: &Path, bytes: &[u8]) -> IdeResult<f64> {
    write_atomic_impl(path, bytes, false, true, true)
}

fn write_atomic_impl(
    path: &Path,
    bytes: &[u8],
    allow_in_place: bool,
    private: bool,
    sync_data: bool,
) -> IdeResult<f64> {
    #[cfg(not(unix))]
    let _ = private;
    let target = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let existing = fs::metadata(&target).ok();
    if existing.as_ref().is_some_and(|m| m.is_dir()) {
        return Err(IdeError::invalid(format!("{} is a directory", target.display())));
    }
    let tmp = temp_path_for(&target);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if existing.is_some() || !allow_in_place {
        use std::os::unix::fs::OpenOptionsExt;
        // Replacement bytes must not become readable before the final
        // permissions are restored, even when the directory has a loose umask.
        options.mode(0o600);
    }
    let file = options.open(&tmp);
    let mut file = match file {
        Ok(f) => f,
        Err(e) if allow_in_place && e.kind() == std::io::ErrorKind::PermissionDenied && existing.is_some() => {
            tracing::debug!("cannot create temp file next to {}: {e}; writing in place", target.display());
            fs::write(&target, bytes)?;
            return Ok(mtime_ms(&fs::metadata(&target)?));
        }
        Err(e) => return Err(e.into()),
    };
    let result = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        if sync_data {
            sync(&file, &target)?;
        }
        if let Some(meta) = &existing {
            #[allow(unused_mut)]
            let mut permissions = meta.permissions();
            #[cfg(unix)]
            if private {
                use std::os::unix::fs::PermissionsExt;
                permissions.set_mode(0o600);
            }
            fs::set_permissions(&tmp, permissions)?;
        }
        drop(file);
        retrying(RENAME_ATTEMPTS, RENAME_PAUSE, held_by_another_process, || fs::rename(&tmp, &target))
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(mtime_ms(&fs::metadata(&target)?))
}

/// `file.sync_all()`, except that virtio-fs (macOS VMs) and similar filesystems have no
/// fsync/F_FULLFSYNC (ENOTTY, EINVAL): the write itself already went through, so it is the best
/// durability the filesystem offers. Degrade like SQLite instead of failing the write.
pub fn sync(file: &fs::File, path: &Path) -> std::io::Result<()> {
    match file.sync_all() {
        Err(e) if sync_error_is_tolerable(&e) => {
            tracing::debug!("fsync unsupported for {}: {e}; continuing", path.display());
            Ok(())
        }
        result => result,
    }
}

/// Saves a user's file. An existing one is written in place, as IDEA's `SafeFileOutputStream`
/// does, so it keeps what belongs to the file rather than to its contents: other hard links,
/// extended attributes, ACLs, owner, group and creation date; a read-only one is refused. A copy
/// made next to it first is written back if the write fails and removed after it succeeds. A
/// crash during the write can leave that copy, `.<name>.openidea-tmp-…`, beside a partly written
/// file. A new file is written atomically. Returns the new mtime in ms.
pub fn save_file(path: &Path, bytes: &[u8]) -> IdeResult<f64> {
    save_file_impl(path, bytes, false)
}

/// [`save_file`] that never writes an existing file without that copy: in a folder that allows
/// no new file, it fails and leaves the file as it was.
pub fn save_file_strict(path: &Path, bytes: &[u8]) -> IdeResult<f64> {
    save_file_impl(path, bytes, true)
}

fn save_file_impl(path: &Path, bytes: &[u8], strict: bool) -> IdeResult<f64> {
    let target = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let Some(meta) = fs::metadata(&target).ok().filter(fs::Metadata::is_file) else {
        return write_atomic_impl(path, bytes, !strict, false, true);
    };
    if meta.permissions().readonly() {
        let message = format!("{} is read-only", target.display());
        return Err(IdeError::new(ide_core::error::ErrorKind::PermissionDenied, message));
    }
    let mut opened = None;
    retrying(RENAME_ATTEMPTS, RENAME_PAUSE, held_by_another_process, || {
        opened = Some(fs::OpenOptions::new().write(true).open(&target)?);
        Ok(())
    })?;
    let mut file = opened.expect("opened");
    let backup = match backup_copy(&target) {
        Ok(backup) => Some(backup),
        Err(e) if !strict && e.kind() == std::io::ErrorKind::PermissionDenied => {
            tracing::debug!("cannot copy {} before saving it: {e}; writing in place", target.display());
            None
        }
        Err(e) => return Err(e.into()),
    };
    let written = (|| -> std::io::Result<()> {
        file.set_len(0)?;
        file.write_all(bytes)?;
        sync(&file, &target)
    })();
    match (written, backup) {
        (Ok(()), Some(backup)) => {
            if let Err(e) = fs::remove_file(&backup) {
                tracing::warn!("cannot remove {}: {e}", backup.display());
            }
        }
        (Ok(()), None) => {}
        (Err(e), Some(backup)) => return Err(restore(&mut file, &target, &backup, e)),
        (Err(e), None) => return Err(e.into()),
    }
    drop(file);
    Ok(mtime_ms(&fs::metadata(&target)?))
}

/// A copy of `target` next to it, on disk before `target` is written.
fn backup_copy(target: &Path) -> std::io::Result<PathBuf> {
    let backup = temp_path_for(target);
    let copied =
        fs::copy(target, &backup).and_then(|_| sync(&fs::OpenOptions::new().write(true).open(&backup)?, &backup));
    match copied {
        Ok(()) => Ok(backup),
        Err(e) => {
            let _ = fs::remove_file(&backup);
            Err(e)
        }
    }
}

/// Writing `target` failed with `error`: its content goes back from `backup`. When that fails too,
/// the backup stays and the error names it.
fn restore(file: &mut fs::File, target: &Path, backup: &Path, error: std::io::Error) -> IdeError {
    let restored = (|| -> std::io::Result<()> {
        file.set_len(0)?;
        file.seek(std::io::SeekFrom::Start(0))?;
        std::io::copy(&mut fs::File::open(backup)?, file)?;
        sync(file, target)
    })();
    let mut error = IdeError::from(error);
    match restored {
        Ok(()) => {
            let _ = fs::remove_file(backup);
        }
        Err(e) => {
            tracing::warn!("cannot restore {} from {}: {e}", target.display(), backup.display());
            error.message = format!("{}; its previous content is in {}", error.message, backup.display());
        }
    }
    error
}

