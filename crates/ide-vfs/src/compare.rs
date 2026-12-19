//! Disk comparisons use the same excludes and layered ignore files as the project tree.
use crate::{EntryKind, ExcludeMatcher, rules::GitignoreStack};
use ide_core::{CancellationToken, IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum DirectoryCompareStatus {
    LeftOnly,
    RightOnly,
    Different,
    Equal,
}

/// What makes two files equal (IDEA's "Compare by").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum DirectoryCompareMode {
    /// Identical bytes.
    #[default]
    Content,
    /// The same text once decoded, whatever the encoding, BOM or line separators.
    Text,
    Size,
    SizeAndTimestamp,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryCompareEntry {
    pub path: String,
    pub status: DirectoryCompareStatus,
    pub left_kind: Option<EntryKind>,
    pub right_kind: Option<EntryKind>,
    #[specta(optional)]
    pub left_link: Option<String>,
    #[specta(optional)]
    pub right_link: Option<String>,
    /// File sizes in bytes; directories and symlinks have none.
    #[specta(optional)]
    pub left_size: Option<f64>,
    #[specta(optional)]
    pub right_size: Option<f64>,
    /// Last modification, milliseconds since the Unix epoch.
    #[specta(optional)]
    pub left_modified: Option<f64>,
    #[specta(optional)]
    pub right_modified: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryCompareProgress {
    pub scanned: u32,
    pub compared: u32,
    pub total: Option<u32>,
    pub bytes_read: f64,
    pub path: String,
}

/// One row's synchronisation, applied by [`DirectorySyncOperation`] batches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum DirectorySyncAction {
    CopyToLeft,
    CopyToRight,
    DeleteLeft,
    DeleteRight,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DirectorySyncOperation {
    /// Relative to both comparison roots.
    pub path: String,
    pub action: DirectorySyncAction,
    /// A copy may replace what is already at the destination (confirmed by the user).
    pub overwrite: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DirectorySyncFailure {
    pub path: String,
    pub action: DirectorySyncAction,
    pub message: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DirectorySyncProgress {
    pub done: u32,
    pub total: u32,
    pub path: String,
}

struct Entry {
    kind: EntryKind,
    size: u64,
    modified: Option<f64>,
    link: Option<PathBuf>,
}

impl Entry {
    fn file_size(&self) -> Option<f64> {
        (self.kind == EntryKind::File).then_some(self.size as f64)
    }
}

fn check(cancel: &CancellationToken) -> IdeResult<()> {
    if cancel.is_cancelled() { Err(IdeError::cancelled()) } else { Ok(()) }
}

struct Rules {
    base: PathBuf,
    excludes: ExcludeMatcher,
    ignore: GitignoreStack,
}

impl Rules {
    fn new(root: &Path, project: Option<&Path>, excludes: &[String]) -> Self {
        Self {
            base: project.filter(|p| root.starts_with(p)).unwrap_or(root).to_path_buf(),
            excludes: ExcludeMatcher::new(excludes),
            ignore: GitignoreStack::new(root),
        }
    }

    fn excluded(&self, path: &Path, dir: bool) -> bool {
        path.file_name().is_some_and(|n| n == ".git")
            || self.excludes.is_excluded(path.strip_prefix(&self.base).unwrap_or(path))
            || self.ignore.is_ignored(path, dir)
    }
}

/// One side of a comparison: a folder on disk, or a folder inside an archive (`x.jar`,
/// `x.jar!`, `x.jar!/META-INF`), compared read-only like IDEA's `jar://` file system.
enum Root {
    Disk(PathBuf),
    Archive { archive: PathBuf, dir: String },
}

impl Root {
    fn of(path: &Path) -> IdeResult<Self> {
        if let Some((archive, dir)) = crate::split_archive_path(path) {
            return Ok(Self::Archive { archive, dir });
        }
        let meta = fs::metadata(path)?;
        if meta.is_file() && crate::is_archive_file(path) {
            return Ok(Self::Archive { archive: path.to_path_buf(), dir: String::new() });
        }
        if !meta.is_dir() {
            return Err(IdeError::invalid(format!("{} is not a directory", path.display())));
        }
        Ok(Self::Disk(path.to_path_buf()))
    }

    /// Streams the file at `rel` to `f`, from disk or out of the archive, never whole in memory.
    fn with_reader<R>(&self, rel: &str, f: impl FnOnce(&mut dyn Read) -> IdeResult<R>) -> IdeResult<R> {
        match self {
            Self::Disk(root) => f(&mut fs::File::open(root.join(rel))?),
            Self::Archive { archive, dir } => {
                Ok(crate::archive::with_archive_entry(archive, &archive_child(dir, rel), |r, _| f(r))?.0)
            }
        }
    }

    /// The whole file, for comparisons capped by [`TEXT_COMPARE_LIMIT`].
    fn read(&self, rel: &str) -> IdeResult<Vec<u8>> {
        self.with_reader(rel, |r| {
            let mut bytes = Vec::new();
            r.read_to_end(&mut bytes)?;
            Ok(bytes)
        })
    }
}

fn archive_child(dir: &str, rel: &str) -> String {
    if dir.is_empty() { rel.to_owned() } else { format!("{dir}/{rel}") }
}

/// Whether `path` is compared as an archive, whose entries are never synchronised.
pub fn is_archive_comparison_root(path: &Path) -> bool {
    crate::is_archive_path(path) || crate::is_archive_file(path) && fs::metadata(path).is_ok_and(|m| m.is_file())
}

fn scan(
    root: &Root,
    project: Option<&Path>,
    excludes: &[String],
    cancel: &CancellationToken,
    progress: &mut DirectoryCompareProgress,
    emit: &impl Fn(DirectoryCompareProgress),
) -> IdeResult<BTreeMap<String, Entry>> {
    let root = match root {
        Root::Disk(root) => root,
        Root::Archive { archive, dir } => {
            // Archive entries are never ignored or excluded, as in the Project view.
            let mut result = BTreeMap::new();
            for item in crate::archive::archive_tree(archive, dir)? {
                check(cancel)?;
                let kind = if item.dir { EntryKind::Dir } else { EntryKind::File };
                result.insert(item.path.clone(), Entry { kind, size: item.size, modified: item.modified, link: None });
                progress.scanned += 1;
                progress.path = item.path;
                emit(progress.clone());
            }
            return Ok(result);
        }
    };
    let rules = Rules::new(root, project, excludes);
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        check(cancel)?;
        for item in fs::read_dir(dir)? {
            check(cancel)?;
            let path = item?.path();
            let meta = fs::symlink_metadata(&path)?;
            if rules.excluded(&path, meta.is_dir()) {
                continue;
            }
            let kind = if meta.file_type().is_symlink() {
                EntryKind::Symlink
            } else if meta.is_dir() {
                pending.push(path.clone());
                EntryKind::Dir
            } else if meta.is_file() {
                EntryKind::File
            } else {
                continue;
            };
            let rel = path.strip_prefix(root).map_err(|e| IdeError::internal(e.to_string()))?;
            let rel = ide_core::ipc_path::to_ipc(rel);
            let link = if kind == EntryKind::Symlink { Some(fs::read_link(&path)?) } else { None };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as f64);
            result.insert(rel.clone(), Entry { kind, size: meta.len(), modified, link });
            progress.scanned += 1;
            progress.path = rel;
            emit(progress.clone());
        }
    }
    Ok(result)
}

fn hash(
    file: &mut dyn Read,
    cancel: &CancellationToken,
    progress: &mut DirectoryCompareProgress,
    emit: &impl Fn(DirectoryCompareProgress),
) -> IdeResult<gix::hash::ObjectId> {
    let mut hash = gix::hash::hasher(gix::hash::Kind::Sha256);
    let mut buffer = [0; 64 * 1024];
    loop {
        check(cancel)?;
        let len = file.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        hash.update(&buffer[..len]);
        progress.bytes_read += len as f64;
        emit(progress.clone());
    }
    hash.try_finalize().map_err(|e| IdeError::internal(e.to_string()))
}

/// Modification times this close count as equal: FAT and some network filesystems store
/// them to the second or two, and copies may round them.
const TIMESTAMP_TOLERANCE_MS: f64 = 2000.0;

/// Text mode decodes both files; larger ones are compared by their bytes only.
const TEXT_COMPARE_LIMIT: u64 = crate::encoding::LARGE_FILE_THRESHOLD;

fn same_text(left: &Root, right: &Root, rel: &str, cancel: &CancellationToken) -> IdeResult<bool> {
    let decode = |root: &Root| -> IdeResult<Option<String>> {
        check(cancel)?;
        let (text, _, _, binary) = crate::encoding::decode_owned(root.read(rel)?);
        Ok((!binary).then(|| text.replace("\r\n", "\n").replace('\r', "\n")))
    };
    Ok(match decode(left)? {
        Some(a) => decode(right)?.is_some_and(|b| a == b),
        None => false,
    })
}

/// Content checks compare sizes before reading anything, then hash equal-sized files in
/// bounded, cancellable chunks; symlinks compare their link text and are never traversed.
/// Either side may be an archive (or a folder inside one), read without extracting it.
pub fn compare_directories(
    left: &Path,
    right: &Path,
    mode: DirectoryCompareMode,
    project: Option<&Path>,
    excludes: &[String],
    cancel: &CancellationToken,
    emit: impl Fn(DirectoryCompareProgress),
) -> IdeResult<Vec<DirectoryCompareEntry>> {
    check(cancel)?;
    let mut progress = DirectoryCompareProgress::default();
    emit(progress.clone());
    let (left, right) = (Root::of(left)?, Root::of(right)?);
    let l = scan(&left, project, excludes, cancel, &mut progress, &emit)?;
    let r = scan(&right, project, excludes, cancel, &mut progress, &emit)?;
    let mut paths: Vec<_> = l.keys().chain(r.keys()).cloned().collect();
    paths.sort();
    paths.dedup();
    progress.total = Some(paths.len() as u32);
    let mut rows = BTreeMap::new();
    for path in paths {
        check(cancel)?;
        progress.path.clone_from(&path);
        let status = match (l.get(&path), r.get(&path)) {
            (Some(_), None) => DirectoryCompareStatus::LeftOnly,
            (None, Some(_)) => DirectoryCompareStatus::RightOnly,
            (Some(a), Some(b)) => {
                let equal = a.kind == b.kind
                    && match a.kind {
                        EntryKind::Dir => true,
                        EntryKind::Symlink => a.link == b.link,
                        EntryKind::File => {
                            let same_bytes = |progress: &mut DirectoryCompareProgress| -> IdeResult<bool> {
                                Ok(a.size == b.size
                                    && left.with_reader(&path, |r| hash(r, cancel, progress, &emit))?
                                        == right.with_reader(&path, |r| hash(r, cancel, progress, &emit))?)
                            };
                            match mode {
                                DirectoryCompareMode::Content => same_bytes(&mut progress)?,
                                DirectoryCompareMode::Size => a.size == b.size,
                                DirectoryCompareMode::SizeAndTimestamp => {
                                    a.size == b.size
                                        && match (a.modified, b.modified) {
                                            (Some(x), Some(y)) => (x - y).abs() <= TIMESTAMP_TOLERANCE_MS,
                                            _ => false,
                                        }
                                }
                                DirectoryCompareMode::Text => {
                                    same_bytes(&mut progress)?
                                        || a.size.max(b.size) <= TEXT_COMPARE_LIMIT
                                            && same_text(&left, &right, &path, cancel)?
                                }
                            }
                        }
                    };
                if equal { DirectoryCompareStatus::Equal } else { DirectoryCompareStatus::Different }
            }
            _ => unreachable!(),
        };
        let (a, b) = (l.get(&path), r.get(&path));
        let link = |e: Option<&Entry>| e.and_then(|e| e.link.as_ref()).map(|p| p.to_string_lossy().into_owned());
        rows.insert(
            path.clone(),
            DirectoryCompareEntry {
                path: path.clone(),
                status,
                left_kind: a.map(|e| e.kind),
                right_kind: b.map(|e| e.kind),
                left_link: link(a),
                right_link: link(b),
                left_size: a.and_then(Entry::file_size),
                right_size: b.and_then(Entry::file_size),
                left_modified: a.and_then(|e| e.modified),
                right_modified: b.and_then(|e| e.modified),
            },
        );
        progress.compared += 1;
        emit(progress.clone());
    }
    let changed: Vec<_> =
        rows.values().filter(|r| r.status != DirectoryCompareStatus::Equal).map(|r| r.path.clone()).collect();
    for path in changed {
        for parent in Path::new(&path).ancestors().skip(1) {
            if let Some(row) = rows.get_mut(&ide_core::ipc_path::to_ipc(parent))
                && row.status == DirectoryCompareStatus::Equal
            {
                row.status = DirectoryCompareStatus::Different;
            }
        }
    }
    check(cancel)?;
    Ok(rows.into_values().collect())
}

/// Merges a subtree without following links inside the comparison roots. Existing files
/// require explicit overwrite; directory merges preserve destination-only entries.
pub fn copy_merge(
    from: &Path,
    to: &Path,
    overwrite: bool,
    project: Option<&Path>,
    excludes: &[String],
    roots: (&Path, &Path),
) -> IdeResult<()> {
    fn resolve(path: &Path) -> IdeResult<PathBuf> {
        if path.exists() {
            return Ok(dunce::canonicalize(path)?);
        }
        let parent = path.parent().ok_or_else(|| IdeError::invalid("copy requires an absolute path"))?;
        Ok(resolve(parent)?.join(path.file_name().ok_or_else(|| IdeError::invalid("missing file name"))?))
    }
    if !from.is_absolute() || !to.is_absolute() {
        return Err(IdeError::invalid("copy requires absolute paths"));
    }
    if !from.starts_with(roots.0) || !to.starts_with(roots.1) {
        return Err(IdeError::invalid("copy paths must belong to the comparison roots"));
    }
    let source = resolve(from)?;
    let target = resolve(to)?;
    if source.starts_with(&target) || target.starts_with(&source) {
        return Err(IdeError::invalid("cannot copy overlapping paths"));
    }
    for parent in to.ancestors().skip(1) {
        // The user explicitly selected this root; aliases above it (e.g. /tmp
        // on macOS) are valid. Links inside the copied subtree are not followed.
        if to == roots.1 || parent == roots.1 {
            break;
        }
        if fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(IdeError::invalid("cannot copy through a destination symlink"));
        }
    }
    let source_base = project.filter(|p| from.starts_with(p)).or(Some(roots.0));
    let target_base = project.filter(|p| to.starts_with(p)).or(Some(roots.1));
    let rules = Rules::new(from, source_base, excludes);
    let target_rules = Rules::new(to, target_base, excludes);
    // Find a conflict before writing anything, so declining to overwrite leaves the
    // destination untouched. Nothing below a missing destination can conflict.
    if !overwrite {
        let mut pending = vec![(from.to_path_buf(), to.to_path_buf())];
        while let Some((src, dst)) = pending.pop() {
            let meta = fs::symlink_metadata(&src)?;
            if rules.excluded(&src, meta.is_dir()) || target_rules.excluded(&dst, meta.is_dir()) {
                continue;
            }
            let Ok(existing) = fs::symlink_metadata(&dst) else { continue };
            if !(meta.is_dir() && existing.is_dir()) {
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, dst.display().to_string()).into());
            }
            for entry in fs::read_dir(&src)? {
                let entry = entry?;
                pending.push((entry.path(), dst.join(entry.file_name())));
            }
        }
    }
    let mut pending = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((src, dst)) = pending.pop() {
        let meta = fs::symlink_metadata(&src)?;
        if rules.excluded(&src, meta.is_dir()) || target_rules.excluded(&dst, meta.is_dir()) {
            continue;
        }
        let existing = fs::symlink_metadata(&dst).ok();
        let merge = meta.is_dir() && existing.as_ref().is_some_and(|m| m.is_dir());
        if existing.is_some() && !merge && !overwrite {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, dst.display().to_string()).into());
        }
        if meta.is_dir() {
            if existing.is_some() && !merge {
                crate::delete(&dst)?;
            }
            fs::create_dir_all(&dst)?;
            for entry in fs::read_dir(&src)? {
                let entry = entry?;
                pending.push((entry.path(), dst.join(entry.file_name())));
            }
        } else {
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            // Stage the complete file before touching its destination.
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let temp = dst.with_file_name(format!(".openidea-copy-{}-{id}", std::process::id()));
            let mut staged = false;
            let result: IdeResult<()> = (|| {
                #[cfg(windows)]
                if meta.file_type().is_symlink() {
                    use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
                    let target = fs::read_link(&src)?;
                    if meta.file_type().is_symlink_dir() {
                        symlink_dir(target, &temp)?;
                    } else {
                        symlink_file(target, &temp)?;
                    }
                } else {
                    crate::copy(&src, &temp)?;
                }
                #[cfg(not(windows))]
                crate::copy(&src, &temp)?;
                staged = true;
                // Recheck after staging: another writer may have created the target.
                if fs::symlink_metadata(&dst).is_ok() {
                    if !overwrite {
                        return Err(
                            std::io::Error::new(std::io::ErrorKind::AlreadyExists, dst.display().to_string()).into()
                        );
                    }
                    crate::delete(&dst)?;
                }
                fs::rename(&temp, &dst)?;
                Ok(())
            })();
            if let Err(error) = &result
                && (staged || error.kind != ide_core::error::ErrorKind::AlreadyExists)
            {
                let _ = crate::delete_permanently(&temp);
            }
            result?;
        }
    }
    Ok(())
}

