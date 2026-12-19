//! Raw byte access for non-text viewers (image viewer, hex view): a cheap
//! probe deciding whether a file is text, and bounded reads encoded as base64
//! so they travel over JSON IPC compactly.

use crate::encoding::looks_binary;
use crate::{READ_ONLY_THRESHOLD, SNIFF_LEN};
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Largest chunk one [`read_range`] call returns (the hex view pages through files).
pub const MAX_RANGE_LEN: u32 = 1024 * 1024;
/// Largest image [`read_data_url`] inlines.
pub const MAX_IMAGE_SIZE: u64 = 64 * 1024 * 1024;

/// What the editor needs to know before choosing a viewer for a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct FileProbe {
    pub size: u64,
    /// Content looks binary (same heuristic as text loading).
    pub binary: bool,
    /// Above the read-only threshold: the text editor would open it read-only.
    pub too_large: bool,
}

/// A slice of a file: `data` is base64; `total` is the file size.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ByteRange {
    pub offset: u64,
    pub data: String,
    pub total: u64,
}

/// Entry bytes of an archive path (`<archive>!/<entry>`), `None` for ordinary paths.
fn archive_bytes(path: &Path, limit: u64) -> IdeResult<Option<Vec<u8>>> {
    let Some((archive, entry)) = crate::split_archive_path(path) else { return Ok(None) };
    let (size, _) = crate::archive::entry_size(&archive, &entry)?;
    if size > limit {
        return Err(IdeError::invalid(format!("{} is too large ({} MiB)", path.display(), size / (1024 * 1024))));
    }
    Ok(Some(crate::read_archive_entry(&archive, &entry)?.0))
}

/// Reads only the head of the file to classify it.
pub fn probe(path: &Path) -> IdeResult<FileProbe> {
    if let Some((archive, entry)) = crate::split_archive_path(path) {
        let (size, _) = crate::archive::entry_size(&archive, &entry)?;
        let head =
            if size > crate::MAX_OPEN_SIZE { Vec::new() } else { crate::read_archive_entry(&archive, &entry)?.0 };
        return Ok(FileProbe { size, binary: looks_binary(&head), too_large: size > READ_ONLY_THRESHOLD });
    }
    let meta = fs::metadata(path)?;
    if meta.is_dir() {
        return Err(IdeError::invalid(format!("{} is a directory", path.display())));
    }
    let mut head = Vec::with_capacity(SNIFF_LEN);
    File::open(path)?.take(SNIFF_LEN as u64).read_to_end(&mut head)?;
    Ok(FileProbe { size: meta.len(), binary: looks_binary(&head), too_large: meta.len() > READ_ONLY_THRESHOLD })
}

/// Reads up to `len` bytes (capped at [`MAX_RANGE_LEN`]) from `offset`.
pub fn read_range(path: &Path, offset: u64, len: u32) -> IdeResult<ByteRange> {
    if let Some(bytes) = archive_bytes(path, crate::MAX_OPEN_SIZE)? {
        let total = bytes.len() as u64;
        let offset = offset.min(total);
        let end = (offset + u64::from(len.min(MAX_RANGE_LEN))).min(total);
        return Ok(ByteRange { offset, data: base64(&bytes[offset as usize..end as usize]), total });
    }
    let mut file = File::open(path)?;
    let total = file.metadata()?.len();
    let offset = offset.min(total);
    let len = u64::from(len.min(MAX_RANGE_LEN)).min(total - offset);
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::with_capacity(len as usize);
    file.take(len).read_to_end(&mut buf)?;
    Ok(ByteRange { offset, data: base64(&buf), total })
}

/// MIME type of the image formats the viewer shows, by extension.
pub fn image_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        _ => return None,
    })
}

/// The server and share of a Windows network path (`\\server\share\…`, also written with `/`
/// or as `\\?\UNC\…`).
#[cfg(windows)]
fn share(path: &Path) -> Option<(&std::ffi::OsStr, &std::ffi::OsStr)> {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let Component::Prefix(prefix) = components.next()? else { return None };
    match prefix.kind() {
        // `//?/UNC/server/share`, the spelling a canonical share path crosses the IPC boundary
        // in (`ide_core::ipc_path`): with `/`, `std` reads the share `UNC` of a server `?`.
        Prefix::UNC(device, unc) if device == "?" => {
            let names = (components.next()?, components.next()?, components.next()?);
            match names {
                (Component::RootDir, Component::Normal(server), Component::Normal(share))
                    if unc.eq_ignore_ascii_case("UNC") =>
                {
                    Some((server, share))
                }
                _ => None,
            }
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some((server, share)),
        _ => None,
    }
}

/// Whether `path` names a file on one of this machine's drives. On Windows that is an absolute
/// path starting at a drive letter. Every other spelling can lead to a server, and opening a
/// share signs in to its server with the user's credentials: `\\server\share`, `\\?\UNC\…`,
/// device paths, and `\??\UNC\…`, which carries no prefix `std` knows and which Windows opens
/// as written.
pub fn on_local_drive(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        path.is_absolute()
            && matches!(
                path.components().next(),
                Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            )
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        true
    }
}

/// Whether two network paths are on the same share of the same server.
pub fn same_share(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        let same = |x: &std::ffi::OsStr, y: &std::ffi::OsStr| x.eq_ignore_ascii_case(y);
        matches!((share(a), share(b)), (Some(a), Some(b)) if same(a.0, b.0) && same(a.1, b.1))
    }
    #[cfg(not(windows))]
    {
        let _ = (a, b);
        false
    }
}

/// Whether a path written in content (Markdown, a page, an agent's reply) may be opened: one
/// on a local drive, or on the share one of `opened` (what the user opened) is on.
pub fn content_path_allowed<P: AsRef<Path>>(path: &Path, opened: &[P]) -> bool {
    on_local_drive(path) || opened.iter().any(|o| same_share(o.as_ref(), path))
}

/// The whole image as a `data:` URL (allowed by the webview's CSP, unlike file URLs). The path
/// often comes from text someone else wrote (Markdown): see [`content_path_allowed`].
pub fn read_data_url(path: &Path, opened: &[std::path::PathBuf]) -> IdeResult<String> {
    if !content_path_allowed(path, opened) {
        return Err(IdeError::invalid(format!("{} is not on a local drive or an opened share", path.display())));
    }
    let mime =
        image_mime(path).ok_or_else(|| IdeError::invalid(format!("{} is not a supported image", path.display())))?;
    if let Some(bytes) = archive_bytes(path, MAX_IMAGE_SIZE)? {
        return Ok(format!("data:{mime};base64,{}", base64(&bytes)));
    }
    let meta = fs::metadata(path)?;
    if meta.len() > MAX_IMAGE_SIZE {
        return Err(IdeError::invalid(format!(
            "{} is too large to preview ({} MiB)",
            path.display(),
            meta.len() / (1024 * 1024)
        )));
    }
    let bytes = fs::read(path)?;
    Ok(format!("data:{mime};base64,{}", base64(&bytes)))
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        let sextet = |shift: u32| ALPHABET[((n >> shift) & 63) as usize] as char;
        out.push(sextet(18));
        out.push(sextet(12));
        out.push(if chunk.len() > 1 { sextet(6) } else { '=' });
        out.push(if chunk.len() > 2 { sextet(0) } else { '=' });
    }
    out
}

