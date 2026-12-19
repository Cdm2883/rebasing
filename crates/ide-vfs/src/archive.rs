//! Read-only browsing of zip archives (jar, zip, war…) and tars, plain or
//! gzip'd (Zig keeps its fetched packages as `.tar.gz` blobs, Helm its charts as
//! `.tgz`), IDEA's `jar://` file system:
//! `<archive>!` is the archive's root and `<archive>!/<entry>` an entry inside
//! it. Listing and reading go through a small cache of parsed central
//! directories, refreshed when the archive changes on disk.

use crate::{EntryKind, FileEntry, mtime_ms, natural_cmp};
use ide_core::{IdeError, IdeResult};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::SystemTime;

/// File extensions browsed as zip archives: IDEA's, and the zip-based packages of
/// Python (`whl`) and .NET (`nupkg`).
pub const ARCHIVE_EXTENSIONS: &[&str] = &["jar", "zip", "war", "ear", "aar", "srcjar", "apk", "egg", "whl", "nupkg"];

/// Separator between the archive and the entry path (`/jdk/lib/src.zip!/java.base/…`).
pub const ARCHIVE_SEPARATOR: char = '!';

/// Parsed archives kept open.
const CACHE_SIZE: usize = 8;

/// Whether `path` names a file browsed as an archive: a zip extension, or a
/// tar (`x.tar`, `x.tar.gz`, `x.tgz`).
pub fn is_archive_file(path: &Path) -> bool {
    if tar_kind(path).is_some() {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ARCHIVE_EXTENSIONS.iter().any(|a| a.eq_ignore_ascii_case(e)))
}

#[derive(Clone, Copy)]
enum TarKind {
    Plain,
    Gzip,
}

fn tar_kind(path: &Path) -> Option<TarKind> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Some(TarKind::Gzip)
    } else if name.ends_with(".tar") {
        Some(TarKind::Plain)
    } else {
        None
    }
}

/// The tar stream of `file`, decompressed when gzip'd.
fn tar_archive<'a>(kind: TarKind, file: impl Read + 'a) -> tar::Archive<Box<dyn Read + 'a>> {
    let reader: Box<dyn Read + 'a> = match kind {
        TarKind::Plain => Box::new(file),
        TarKind::Gzip => Box::new(flate2::read::GzDecoder::new(file)),
    };
    tar::Archive::new(reader)
}

/// `(archive, entry)` for `<archive>!` (entry `""`) or `<archive>!/<entry>`;
/// `None` for ordinary paths. The entry is `/`-separated without leading or trailing `/`.
pub fn split_archive_path(path: &Path) -> Option<(PathBuf, String)> {
    let s = path.to_str()?;
    for (i, _) in s.match_indices(ARCHIVE_SEPARATOR) {
        let rest = &s[i + 1..];
        if !(rest.is_empty() || rest.starts_with(['/', '\\'])) {
            continue;
        }
        let archive = Path::new(&s[..i]);
        if is_archive_file(archive) {
            let entry = rest.replace('\\', "/");
            return Some((archive.to_path_buf(), entry.trim_matches('/').to_owned()));
        }
    }
    None
}

/// Whether `path` lies inside an archive (`<archive>!…`).
pub fn is_archive_path(path: &Path) -> bool {
    split_archive_path(path).is_some()
}

/// The root of `archive` as a browsable folder: `<archive>!`.
pub fn archive_root(archive: &Path) -> PathBuf {
    let mut s = archive.as_os_str().to_owned();
    s.push("!");
    PathBuf::from(s)
}

/// `<archive>!/<entry>` (the root for an empty entry).
pub fn archive_entry_path(archive: &Path, entry: &str) -> PathBuf {
    let entry = entry.trim_matches('/');
    if entry.is_empty() {
        return archive_root(archive);
    }
    let mut s = archive.as_os_str().to_owned();
    s.push("!/");
    s.push(entry);
    PathBuf::from(s)
}

struct Node {
    dir: bool,
    size: u64,
    /// The entry's own modification time (ms since the epoch), when the archive records one.
    modified: Option<f64>,
    /// Index in the zip's central directory (`None` for implicit directories).
    index: Option<usize>,
    children: Vec<String>,
}

struct Archive {
    stamp: (Option<SystemTime>, u64),
    mtime_ms: f64,
    /// Entry path (`""` = root) → node.
    nodes: HashMap<String, Node>,
    contents: Contents,
}

/// Where entry contents come from: a random-access zip, or a tar that is
/// re-scanned per read (package tarballs are small).
enum Contents {
    Zip(Mutex<zip::ZipArchive<File>>),
    Tar(TarKind, Mutex<File>),
}

/// Most recently used first.
type Cache = Vec<(PathBuf, Arc<Archive>)>;

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

fn zip_error(archive: &Path, e: zip::result::ZipError) -> IdeError {
    match e {
        zip::result::ZipError::Io(e) => e.into(),
        zip::result::ZipError::FileNotFound => IdeError::not_found(format!("entry not found in {}", archive.display())),
        e => IdeError::invalid(format!("{}: {e}", archive.display())),
    }
}

/// Normalises a zip entry name: `/`-separated, no leading `/` or `./`, no trailing `/`.
fn clean_name(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect();
    (!parts.is_empty() && !parts.contains(&"..")).then(|| parts.join("/"))
}

fn parent_of(name: &str) -> (&str, &str) {
    match name.rfind('/') {
        Some(i) => (&name[..i], &name[i + 1..]),
        None => ("", name),
    }
}

impl Archive {
    fn open(path: &Path, stamp: (Option<SystemTime>, u64), mtime_ms: f64) -> IdeResult<Self> {
        let file = File::open(path)?;
        let (nodes, contents) = if let Some(kind) = tar_kind(path) {
            (tar_nodes(kind, &file)?, Contents::Tar(kind, Mutex::new(file)))
        } else {
            let mut zip = zip::ZipArchive::new(file).map_err(|e| zip_error(path, e))?;
            let nodes = zip_nodes(&mut zip)?;
            (nodes, Contents::Zip(Mutex::new(zip)))
        };
        Ok(Self { stamp, mtime_ms, nodes, contents })
    }
}

/// The directory tree of a zip, with each entry's central-directory index.
fn zip_nodes(zip: &mut zip::ZipArchive<File>) -> IdeResult<HashMap<String, Node>> {
    let mut nodes: HashMap<String, Node> = HashMap::new();
    nodes.insert(String::new(), Node { dir: true, size: 0, modified: None, index: None, children: Vec::new() });
    for i in 0..zip.len() {
        let Ok(file) = zip.by_index_raw(i) else { continue };
        let Ok(name) = file.name() else { continue };
        let Some(name) = clean_name(&name) else { continue };
        let (dir, size) = (file.is_dir(), file.size());
        let modified = file
            .last_modified()
            .map(|t| dos_time_ms(t.year().into(), t.month().into(), t.day().into(), t.hour(), t.minute(), t.second()));
        drop(file);
        add_entry(&mut nodes, name, i, dir, size, modified);
    }
    Ok(link_children(nodes))
}

/// The directory tree of a tar, with each entry's ordinal position.
/// Entries are re-read by streaming the (decompressed) tar again.
fn tar_nodes(kind: TarKind, file: &File) -> IdeResult<HashMap<String, Node>> {
    let mut nodes: HashMap<String, Node> = HashMap::new();
    nodes.insert(String::new(), Node { dir: true, size: 0, modified: None, index: None, children: Vec::new() });
    let mut tar = tar_archive(kind, file);
    for (i, entry) in tar.entries()?.enumerate() {
        let Ok(entry) = entry else { break };
        let Ok(name) = entry.path().map(|p| p.to_string_lossy().into_owned()) else { continue };
        let Some(name) = clean_name(&name) else { continue };
        let (dir, size) = match entry.header().entry_type().is_dir() {
            true => (true, 0),
            false => (false, entry.header().size().unwrap_or_default()),
        };
        let modified = entry.header().mtime().ok().map(|s| s as f64 * 1000.0);
        add_entry(&mut nodes, name, i, dir, size, modified);
    }
    Ok(link_children(nodes))
}

/// A zip's MS-DOS timestamp (no time zone) as milliseconds since the epoch, read as UTC:
/// what matters is comparing two entries' times, which share the convention.
fn dos_time_ms(year: i64, month: i64, day: i64, hour: u8, minute: u8, second: u8) -> f64 {
    // Days from civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let seconds = days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
    seconds as f64 * 1000.0
}

fn add_entry(
    nodes: &mut HashMap<String, Node>,
    name: String,
    index: usize,
    dir: bool,
    size: u64,
    modified: Option<f64>,
) {
    let mut parent = parent_of(&name).0;
    while !nodes.contains_key(parent) {
        nodes.insert(parent.to_owned(), Node { dir: true, size: 0, modified: None, index: None, children: Vec::new() });
        parent = parent_of(parent).0;
    }
    let node = nodes.entry(name).or_insert(Node { dir, size: 0, modified: None, index: None, children: Vec::new() });
    node.dir |= dir;
    node.index = Some(index);
    node.size = if node.dir { 0 } else { size };
    node.modified = modified;
}

/// Makes every named entry a child of its parent folder node.
fn link_children(mut nodes: HashMap<String, Node>) -> HashMap<String, Node> {
    let links: Vec<(String, String)> = nodes
        .keys()
        .filter(|k| !k.is_empty())
        .map(|k| {
            let (parent, base) = parent_of(k);
            (parent.to_owned(), base.to_owned())
        })
        .collect();
    for (parent, base) in links {
        if let Some(p) = nodes.get_mut(&parent) {
            p.dir = true;
            p.children.push(base);
        }
    }
    nodes
}

/// The parsed archive at `path`, from the cache unless it changed on disk.
fn archive(path: &Path) -> IdeResult<Arc<Archive>> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(IdeError::invalid(format!("{} is not an archive", path.display())));
    }
    let stamp = (meta.modified().ok(), meta.len());
    {
        let mut cache = CACHE.lock();
        if let Some(i) = cache.iter().position(|(p, a)| p == path && a.stamp == stamp) {
            let hit = cache.remove(i);
            let a = hit.1.clone();
            cache.insert(0, hit);
            return Ok(a);
        }
    }
    let parsed = Arc::new(Archive::open(path, stamp, mtime_ms(&meta))?);
    let mut cache = CACHE.lock();
    cache.retain(|(p, _)| p != path);
    cache.insert(0, (path.to_path_buf(), parsed.clone()));
    cache.truncate(CACHE_SIZE);
    Ok(parsed)
}

/// Lists one folder of an archive (`dir` = `""` for its root): directories
/// first, then files, in natural order. Entries are never ignored or excluded.
pub fn read_archive_dir(archive_path: &Path, dir: &str) -> IdeResult<Vec<FileEntry>> {
    let a = archive(archive_path)?;
    let dir = dir.trim_matches('/');
    let node = a
        .nodes
        .get(dir)
        .ok_or_else(|| IdeError::not_found(format!("{dir} not found in {}", archive_path.display())))?;
    if !node.dir {
        return Err(IdeError::invalid(format!("{dir} is not a directory")));
    }
    let mut entries: Vec<FileEntry> = node
        .children
        .iter()
        .filter_map(|name| {
            let full = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
            let child = a.nodes.get(&full)?;
            Some(FileEntry {
                name: name.clone(),
                path: archive_entry_path(archive_path, &full).into(),
                kind: if child.dir { EntryKind::Dir } else { EntryKind::File },
                size: child.size,
                mtime_ms: a.mtime_ms,
                ignored: false,
                excluded: false,
                hidden: name.starts_with('.'),
                target_kind: None,
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        let (da, db) = (a.kind == EntryKind::Dir, b.kind == EntryKind::Dir);
        db.cmp(&da).then_with(|| natural_cmp(&a.name, &b.name))
    });
    Ok(entries)
}

/// One entry below a folder of an archive, for Compare Directories.
pub(crate) struct TreeEntry {
    /// Relative to the listed folder, `/`-separated.
    pub path: String,
    pub dir: bool,
    pub size: u64,
    pub modified: Option<f64>,
}

/// Every entry below `dir` of an archive (`""` = its root), in no particular order.
pub(crate) fn archive_tree(archive_path: &Path, dir: &str) -> IdeResult<Vec<TreeEntry>> {
    let a = archive(archive_path)?;
    let dir = dir.trim_matches('/');
    match a.nodes.get(dir) {
        Some(node) if node.dir => {}
        Some(_) => return Err(IdeError::invalid(format!("{dir} is not a directory"))),
        None => return Err(IdeError::not_found(format!("{dir} not found in {}", archive_path.display()))),
    }
    let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
    Ok(a.nodes
        .iter()
        .filter_map(|(name, node)| {
            let path = name.strip_prefix(&prefix).filter(|p| !p.is_empty() && !name.is_empty())?;
            Some(TreeEntry { path: path.to_owned(), dir: node.dir, size: node.size, modified: node.modified })
        })
        .collect())
}

/// Uncompressed size of an archive entry.
pub(crate) fn entry_size(archive_path: &Path, entry: &str) -> IdeResult<(u64, f64)> {
    let a = archive(archive_path)?;
    let node = a
        .nodes
        .get(entry)
        .ok_or_else(|| IdeError::not_found(format!("{entry} not found in {}", archive_path.display())))?;
    if node.dir {
        return Err(IdeError::invalid(format!("{entry} is a directory")));
    }
    Ok((node.size, a.mtime_ms))
}

/// The contents of a file inside an archive, and the archive's mtime (ms).
pub fn read_archive_entry(archive_path: &Path, entry: &str) -> IdeResult<(Vec<u8>, f64)> {
    let max = crate::MAX_OPEN_SIZE;
    let (bytes, mtime) = with_archive_entry(archive_path, entry, |reader, size| {
        let mut bytes = Vec::with_capacity(size.min(max) as usize);
        reader.take(max + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err(IdeError::invalid(format!("{entry} exceeds maximum size ({max} bytes)")));
        }
        Ok(bytes)
    })?;
    Ok((bytes, mtime))
}

/// Streams an archive entry's uncompressed bytes to `f` (with the entry's size), without
/// holding the whole entry in memory; returns `f`'s result and the archive's mtime.
pub(crate) fn with_archive_entry<R>(
    archive_path: &Path,
    entry: &str,
    f: impl FnOnce(&mut dyn Read, u64) -> IdeResult<R>,
) -> IdeResult<(R, f64)> {
    let a = archive(archive_path)?;
    let index = match a.nodes.get(entry) {
        Some(Node { dir: false, index: Some(i), .. }) => *i,
        Some(_) => return Err(IdeError::invalid(format!("{entry} is a directory"))),
        None => return Err(IdeError::not_found(format!("{entry} not found in {}", archive_path.display()))),
    };
    let result = match &a.contents {
        Contents::Zip(zip) => {
            let mut zip = zip.lock();
            let mut file = zip.by_index(index).map_err(|e| zip_error(archive_path, e))?;
            let size = file.size();
            f(&mut file, size)?
        }
        Contents::Tar(kind, file) => {
            let mut file = file.lock();
            file.seek(std::io::SeekFrom::Start(0))?;
            let mut tar = tar_archive(*kind, &mut *file);
            let Some(entry) = tar.entries()?.nth(index) else {
                return Err(IdeError::not_found(format!("{entry} not found in {}", archive_path.display())));
            };
            let mut entry = entry.map_err(|e| IdeError::invalid(format!("{}: {e}", archive_path.display())))?;
            let size = entry.header().size().unwrap_or_default();
            f(&mut entry, size)?
        }
    };
    Ok((result, a.mtime_ms))
}
