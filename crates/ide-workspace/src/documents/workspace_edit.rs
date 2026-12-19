//! Preflight, rollback and grouped undo for edits spanning documents and files.

use super::{DocState, Documents, RegEntry, keys_for};
use ide_core::error::ErrorKind;
use ide_core::{DocId, FileEdit, IdeError, IdeEvent, IdeResult, NullSink, WorkspaceEdit, WorkspaceEditPrecondition};
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, SystemTime};

const MAX_HISTORY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_HISTORY_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const SNAPSHOT_PREFIX: &str = "openidea-workspace-edit-";

struct ActiveEdit<'a>(&'a AtomicBool);
impl<'a> ActiveEdit<'a> {
    fn new(active: &'a AtomicBool) -> Self {
        active.store(true, Ordering::Relaxed);
        Self(active)
    }
}
impl Drop for ActiveEdit<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

pub(super) struct History {
    next: u32,
    reaper: bool,
    records: VecDeque<(u32, Record)>,
}

impl Default for History {
    fn default() -> Self {
        static CLEANUP: Once = Once::new();
        CLEANUP.call_once(|| cleanup_abandoned(&std::env::temp_dir()));
        Self { next: 0, reaper: false, records: VecDeque::new() }
    }
}

impl History {
    fn prune(&mut self, now: SystemTime, max_bytes: u64, max_age: Duration) {
        self.records.retain(|(_, record)| now.duration_since(record.created).unwrap_or_default() < max_age);
        let mut bytes: u64 = self.records.iter().map(|(_, record)| record.bytes).sum();
        while self.records.len() > 20 || bytes > max_bytes {
            let Some((_, record)) = self.records.pop_front() else { break };
            bytes = bytes.saturating_sub(record.bytes);
        }
    }
}

/// A locked owner file distinguishes live snapshots from abandoned undo/staging
/// data. Unknown legacy directories may contain recovery data, so leave them alone.
fn cleanup_abandoned(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_name().to_string_lossy().starts_with(SNAPSHOT_PREFIX)
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            || path.join("recovery").exists()
        {
            continue;
        }
        let Ok(owner) = fs::OpenOptions::new().read(true).write(true).open(path.join("owner.lock")) else { continue };
        if owner.try_lock().is_ok() && !path.join("recovery").exists() {
            // Windows cannot remove an open file. Once unlocked the abandoned
            // directory cannot be acquired by a new transaction (names are unique).
            drop(owner);
            let _ = fs::remove_dir_all(path);
        }
    }
}

fn snapshot_bytes(path: &Path) -> IdeResult<u64> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::read_dir(path)?.try_fold(0u64, |bytes, entry| Ok(bytes.saturating_add(snapshot_bytes(&entry?.path())?)))
    } else {
        Ok(meta.len())
    }
}

struct SavedPath {
    path: PathBuf,
    backup: Option<PathBuf>,
    /// The regular file `path` named when backed up, where the platform can tell.
    file: Option<FileIdentity>,
}

struct Record {
    // Drop the lock before TempDir removes the directory on Windows.
    _owner: fs::File,
    directory: tempfile::TempDir,
    created: SystemTime,
    bytes: u64,
    undone: bool,
    paths: Vec<SavedPath>,
    /// Each document's state, and the file its path named then when that could be resolved.
    documents: Vec<(DocId, DocState, Option<PathBuf>)>,
    /// What the operation that followed this snapshot wrote into each file (see [`Written`]).
    written: Written,
    after: Vec<WorkspaceEditPrecondition>,
    /// External writes seen by each open document as of `after` (see [`Documents::external_writes`]).
    writes: Vec<(DocId, u64)>,
}

fn stale(path: &Path) -> IdeError {
    IdeError::new(ErrorKind::OutOfSync, format!("{} changed; request the refactoring again", path.display()))
}

/// Absolute lexical spelling, without resolving links that resource operations may replace.
fn lexical_path(path: &Path) -> IdeResult<PathBuf> {
    let path = if path.is_absolute() { path.to_owned() } else { std::env::current_dir()?.join(path) };
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    Ok(clean)
}

/// Resolve parent aliases while retaining the last component of resource operations.
fn normalized(path: &Path) -> IdeResult<PathBuf> {
    let clean = lexical_path(path)?;
    let Some(name) = clean.file_name() else { return Ok(clean) };
    let parent = clean.parent().expect("absolute path");
    let parent = dunce::canonicalize(parent).map_err(IdeError::from).or_else(|_| normalized(parent))?;
    Ok(parent.join(name))
}

fn text_path(path: &Path) -> IdeResult<PathBuf> {
    dunce::canonicalize(path).map_err(IdeError::from).or_else(|_| normalized(path))
}

/// Resolve existing parent links one component at a time. Stop before entering
/// any resource operation's namespace, even through another spelling or link chain.
fn after_resources(path: &Path, changed: &[(PathBuf, PathBuf)], links: u32) -> IdeResult<PathBuf> {
    if links > 40 {
        return Err(IdeError::invalid("too many symbolic links in workspace edit"));
    }
    let path = lexical_path(path)?;
    let parts: Vec<_> = path.components().collect();
    let mut current = PathBuf::new();
    for (index, part) in parts.iter().enumerate() {
        current.push(part);
        if let Some((_, resolved)) = changed.iter().find(|(original, _)| *original == current) {
            let suffix: PathBuf = parts[index + 1..].iter().collect();
            return Ok(if suffix.as_os_str().is_empty() { resolved.clone() } else { resolved.join(suffix) });
        }
        if index + 1 == parts.len() || !matches!(part, std::path::Component::Normal(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = fs::read_link(&current)?;
                let target = if target.is_absolute() { target } else { current.parent().expect("parent").join(target) };
                let suffix: PathBuf = parts[index + 1..].iter().collect();
                return after_resources(&target.join(suffix), changed, links + 1);
            }
            Err(error) if !matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                return Err(error.into());
            }
            _ => {}
        }
        if let Ok(canonical) = dunce::canonicalize(&current) {
            current = canonical;
        }
    }
    Ok(current)
}

fn normalize_edit(edit: &WorkspaceEdit) -> IdeResult<WorkspaceEdit> {
    // Later paths below a resource operation refer to its future filesystem
    // state. Preserve that suffix, including links in the old directory tree.
    let mut changed: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut files = Vec::new();
    for file in &edit.files {
        let resolve = |path: &Path, text: bool| -> IdeResult<PathBuf> {
            if ide_core::is_virtual_uri(&path.to_string_lossy()) {
                return Err(IdeError::invalid("library documents are always read-only"));
            }
            if !changed.is_empty() {
                return after_resources(path, &changed, 0);
            }
            if text { text_path(path) } else { normalized(path) }
        };
        let next = match file {
            FileEdit::Edit { path, edits, version } => {
                FileEdit::Edit { path: resolve(path, true)?.into(), edits: edits.clone(), version: *version }
            }
            FileEdit::Create { path, overwrite } => {
                FileEdit::Create { path: resolve(path, false)?.into(), overwrite: *overwrite }
            }
            FileEdit::Rename { from, to } => {
                FileEdit::Rename { from: resolve(from, false)?.into(), to: resolve(to, false)?.into() }
            }
            FileEdit::Delete { path, recursive } => {
                FileEdit::Delete { path: resolve(path, false)?.into(), recursive: *recursive }
            }
        };
        let resources: Vec<_> = match (file, &next) {
            (FileEdit::Rename { from, to }, FileEdit::Rename { from: new_from, to: new_to }) => {
                vec![(from, new_from), (to, new_to)]
            }
            (FileEdit::Create { path, .. }, FileEdit::Create { path: new, .. })
            | (FileEdit::Delete { path, .. }, FileEdit::Delete { path: new, .. }) => vec![(path, new)],
            _ => Vec::new(),
        };
        for (original, resolved) in resources {
            changed.push((lexical_path(original)?, resolved.to_path_buf()));
            changed.push((resolved.to_path_buf(), resolved.to_path_buf()));
        }
        files.push(next);
    }
    Ok(WorkspaceEdit { files, preconditions: edit.preconditions.clone() })
}

fn paths(edit: &WorkspaceEdit) -> IdeResult<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for file in &edit.files {
        match file {
            FileEdit::Edit { path, .. } | FileEdit::Create { path, .. } | FileEdit::Delete { path, .. } => {
                paths.push(path.to_path_buf())
            }
            FileEdit::Rename { from, to } => {
                if to != from && to.starts_with(from) {
                    return Err(IdeError::invalid("cannot move a directory into itself"));
                }
                paths.extend([from.to_path_buf(), to.to_path_buf()]);
            }
        }
    }
    // Include missing parents so rollback/undo also removes directories we create.
    for path in &mut paths {
        while let Some(parent) = path.parent() {
            match fs::symlink_metadata(parent) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => *path = parent.to_owned(),
                Err(e) => return Err(e.into()),
            }
        }
        if path.parent().is_none() {
            return Err(IdeError::invalid("cannot refactor a filesystem root"));
        }
    }
    paths.sort();
    paths.dedup();
    let mut roots: Vec<PathBuf> = Vec::new();
    for path in paths {
        if !roots.iter().any(|p| path.starts_with(p)) {
            roots.push(path);
        }
    }
    Ok(roots)
}

/// On a case-insensitive file system a case-only rename's two roots name one directory entry.
/// Only the spelling on disk keeps a snapshot, so a restore recreates the entry with that name.
/// `keys` are the lowercased roots, to skip the identity check for unrelated paths.
fn spelled_elsewhere(index: usize, roots: &[PathBuf], keys: &[String]) -> bool {
    let on_disk = |path: &Path| {
        path.parent().zip(path.file_name()).is_some_and(|(dir, name)| {
            fs::read_dir(dir).is_ok_and(|entries| entries.flatten().any(|entry| entry.file_name() == name))
        })
    };
    let path = &roots[index];
    let mut aliases = roots.iter().zip(keys).enumerate().filter(|&(other, (alias, key))| {
        other != index && *key == keys[index] && ide_vfs::same_file(path, alias).unwrap_or(false)
    });
    aliases.any(|(_, (alias, _))| on_disk(alias)) && !on_disk(path)
}

fn hash_bytes(hash: &mut blake3::Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

/// Hashes `path` (recursively for a directory). A file in `unsaved` contributes the bytes its
/// buffer would save, not its disk bytes, so saving a buffer leaves the hash unchanged.
fn hash_disk(hash: &mut blake3::Hasher, path: &Path, unsaved: &HashMap<PathBuf, Vec<u8>>) -> IdeResult<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            hash.update(b"missing");
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    hash.update(&[u8::from(meta.permissions().readonly())]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        hash.update(&meta.permissions().mode().to_le_bytes());
    }
    if meta.file_type().is_symlink() {
        hash.update(b"link");
        hash_bytes(hash, fs::read_link(path)?.as_os_str().as_encoded_bytes());
    } else if let Some(bytes) = unsaved.get(path).filter(|_| meta.is_file()) {
        hash.update(b"file");
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    } else if meta.is_file() {
        hash.update(b"file");
        hash.update(&meta.len().to_le_bytes());
        let mut file = fs::File::open(path)?;
        let mut buffer = [0; 64 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
    } else if meta.is_dir() {
        hash.update(b"directory");
        let mut entries = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            hash_bytes(hash, entry.file_name().as_encoded_bytes());
            hash_disk(hash, &entry.path(), unsaved)?;
        }
    } else {
        return Err(IdeError::invalid(format!("{} is not a regular file or directory", path.display())));
    }
    Ok(())
}

/// The bytes saving `state` would write.
fn saved_bytes(state: &DocState) -> IdeResult<Vec<u8>> {
    state.bytes_for_save(&state.doc)
}

/// A reverted edit may leave the dirty flag set even when all saved bytes match.
fn differs_from_disk(state: &DocState) -> IdeResult<bool> {
    let bytes = saved_bytes(state)?;
    match fs::read(&state.path) {
        Ok(disk) => Ok(disk != bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

impl Documents {
    /// Capture disk and unsaved-buffer contents before returning an edit for preview.
    /// Existing preconditions must survive preview filtering and code-action resolution.
    pub fn prepare_workspace_edit(&self, edit: &mut WorkspaceEdit) -> IdeResult<()> {
        let _operation = self.operations.lock();
        if edit.preconditions.is_empty() {
            edit.preconditions = self.fingerprints(&paths(&normalize_edit(edit)?)?)?;
        }
        Ok(())
    }

    /// What each path holds: disk contents, with unsaved buffers in place of their files. Saving
    /// a buffer doesn't change it; edits, external writes and file operations do.
    fn fingerprints(&self, paths: &[PathBuf]) -> IdeResult<Vec<WorkspaceEditPrecondition>> {
        let mut unsaved = HashMap::new();
        for id in self.open_documents() {
            self.with_doc(id, |state| {
                let file = text_path(&state.path)?;
                if state.dirty && paths.iter().any(|path| file.starts_with(path)) && differs_from_disk(state)? {
                    unsaved.insert(file, saved_bytes(state)?);
                }
                Ok(())
            })?;
        }
        paths
            .iter()
            .map(|path| {
                let mut hash = blake3::Hasher::new();
                hash_disk(&mut hash, path, &unsaved)?;
                // Unsaved files not on disk (yet) or outside what the walk above reached.
                let mut extra: Vec<_> =
                    unsaved.iter().filter(|(file, _)| file.starts_with(path) && !file.exists()).collect();
                extra.sort_by(|a, b| a.0.cmp(b.0));
                for (file, bytes) in extra {
                    hash_bytes(&mut hash, file.as_os_str().as_encoded_bytes());
                    hash_bytes(&mut hash, bytes);
                }
                Ok(WorkspaceEditPrecondition { path: path.clone().into(), hash: hash.finalize().to_hex().to_string() })
            })
            .collect()
    }

    /// How many external writes each open document under `roots` has seen, with its path. An
    /// unsaved buffer's file is checked first, for a write the watcher hasn't reported yet.
    fn external_writes(&self, roots: &[PathBuf]) -> IdeResult<Vec<(DocId, u64, PathBuf)>> {
        let mut writes = Vec::new();
        for id in self.open_documents() {
            self.with_doc(id, |state| {
                if roots.iter().any(|p| text_path(&state.path).is_ok_and(|file| file.starts_with(p))) {
                    self.check_disk_conflict(id, state);
                    writes.push((id, state.external_writes, state.path.clone()));
                }
                Ok(())
            })?;
        }
        Ok(writes)
    }

    /// Fingerprints see an unsaved buffer in place of its file, so another program writing that
    /// file since the record was made shows only as a disk conflict. The IDE's own saves don't count.
    fn validate_external_writes(&self, record: &Record, roots: &[PathBuf]) -> IdeResult<()> {
        for (id, writes, path) in self.external_writes(roots)? {
            // A document opened since then starts at zero.
            let before = record.writes.iter().find(|(doc, _)| *doc == id).map_or(0, |(_, writes)| *writes);
            if writes != before {
                return Err(stale(&path));
            }
        }
        Ok(())
    }

    fn validate_preconditions(&self, expected: &[WorkspaceEditPrecondition]) -> IdeResult<()> {
        let current = self.fingerprints(&expected.iter().map(|p| p.path.to_path_buf()).collect::<Vec<_>>())?;
        for (before, after) in expected.iter().zip(current) {
            if before.hash != after.hash {
                return Err(stale(&before.path));
            }
        }
        Ok(())
    }

    /// Preflight every operation on a private copy, then apply with rollback and grouped undo.
    pub fn apply_workspace_edit(&self, edit: &WorkspaceEdit) -> IdeResult<()> {
        self.apply_workspace_edit_inner(edit, true, &mut |_| Ok(()))
    }

    /// [`Self::apply_workspace_edit`] for an agent's edit (the MCP server's tools): undoable the
    /// same way, announced as an agent's (`by_agent`) rather than as a refactoring.
    pub fn apply_agent_workspace_edit(&self, edit: &WorkspaceEdit) -> IdeResult<()> {
        self.apply_workspace_edit_as(edit, true, true, &mut |_| Ok(()))
    }

    /// [`Self::apply_workspace_edit`] for an edit a language server sends (`workspace/applyEdit`).
    /// It comes without a preview, so it is checked against what its files hold when it arrives:
    /// a server versions files the editor never opened too (gopls with `0`). An open document
    /// must still be at the version the server names.
    pub fn apply_server_edit(&self, mut edit: WorkspaceEdit) -> IdeResult<()> {
        self.prepare_workspace_edit(&mut edit)?;
        self.apply_workspace_edit(&edit)
    }

    /// File moves already own a combined move/reference undo record.
    pub fn apply_file_move_edits(&self, edit: &WorkspaceEdit) -> IdeResult<()> {
        self.apply_workspace_edit_inner(edit, false, &mut |_| Ok(()))
    }

    fn apply_workspace_edit_inner(
        &self,
        edit: &WorkspaceEdit,
        remember: bool,
        before_operation: &mut dyn FnMut(usize) -> IdeResult<()>,
    ) -> IdeResult<()> {
        self.apply_workspace_edit_as(edit, remember, false, before_operation)
    }

    fn apply_workspace_edit_as(
        &self,
        edit: &WorkspaceEdit,
        remember: bool,
        by_agent: bool,
        before_operation: &mut dyn FnMut(usize) -> IdeResult<()>,
    ) -> IdeResult<()> {
        let _operation = self.operations.lock();
        if edit.files.is_empty() {
            return Ok(());
        }
        // Validate project rules before path resolution can erase linked components.
        crate::file_ops::validate_workspace_edit_paths(edit)?;
        // Editors know the paths as the edit named them, before link resolution.
        let moves = edit.moves();
        let mut edit = normalize_edit(edit)?;
        let captured = !edit.preconditions.is_empty();
        crate::file_ops::expand_workspace_edit(&mut edit)?;
        self.prepare_workspace_edit(&mut edit)?;
        self.validate_preconditions(&edit.preconditions)?;
        for file in &edit.files {
            if let FileEdit::Edit { path, version: Some(version), .. } = file {
                match self.by_path(path) {
                    Some(doc) if i64::from(self.version(doc)?) != i64::from(*version) => return Err(stale(path)),
                    Some(_) => {}
                    // Servers version files the editor never opened (gopls renames). The
                    // preconditions captured with the edit already cover its disk contents.
                    None if captured => {}
                    None => return Err(stale(path)),
                }
            }
        }
        edit.deduplicate();
        let roots = paths(&edit)?;
        // The watcher may not have delivered an external write yet. Never save
        // an edit over disk contents that differ from a supposedly clean buffer.
        for id in self.open_documents() {
            self.with_doc(id, |state| {
                if !state.dirty
                    && roots.iter().any(|root| text_path(&state.path).is_ok_and(|path| path.starts_with(root)))
                {
                    let loaded = Self::load_as(&state.path, &state.encoding, state.native_to_ascii)?;
                    if ide_text::normalize_line_endings(&loaded.text) != state.doc.text() {
                        return Err(stale(&state.path));
                    }
                }
                Ok(())
            })?;
        }
        self.workspace_edits.lock().prune(SystemTime::now(), MAX_HISTORY_BYTES, MAX_HISTORY_AGE);
        let mut record = self.backup(&roots)?;
        self.preflight(&record, &edit)?;
        fs::remove_dir_all(record.directory.path().join("stage"))?;
        self.validate_preconditions(&edit.preconditions)?;
        // A crash during commit can still need these files. Only a completed
        // commit turns this into an expendable undo snapshot.
        fs::write(record.directory.path().join("recovery"), b"commit in progress")?;
        let _active = ActiveEdit::new(&self.workspace_edit_active);
        if let Err(error) = self.apply_sequence(&edit, before_operation, &mut record.written) {
            return Err(self.recover(record, error, Vec::new()));
        }
        record.after = match self.fingerprints(&roots) {
            Ok(after) => after,
            Err(error) => return Err(self.recover(record, error, Vec::new())),
        };
        record.writes = match self.external_writes(&roots) {
            Ok(writes) => writes.into_iter().map(|(id, writes, _)| (id, writes)).collect(),
            Err(error) => return Err(self.recover(record, error, Vec::new())),
        };
        if let Err(error) = fs::remove_file(record.directory.path().join("recovery")) {
            return Err(self.recover(record, error.into(), Vec::new()));
        }
        if remember {
            let mut history = self.workspace_edits.lock();
            history.next += 1;
            let id = history.next;
            let mut affected: Vec<ide_core::IpcPath> = roots.into_iter().map(Into::into).collect();
            affected.extend(record.documents.iter().map(|(_, state, _)| state.path.clone().into()));
            affected.sort();
            affected.dedup();
            history.records.push_back((id, record));
            if !history.reaper {
                history.reaper = true;
                let weak = Arc::downgrade(&self.workspace_edits);
                std::thread::spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_secs(60));
                        let Some(history) = weak.upgrade() else { break };
                        let mut history = history.lock();
                        history.prune(SystemTime::now(), MAX_HISTORY_BYTES, MAX_HISTORY_AGE);
                        if history.records.is_empty() {
                            history.reaper = false;
                            break;
                        }
                    }
                });
            }
            history.prune(SystemTime::now(), MAX_HISTORY_BYTES, MAX_HISTORY_AGE);
            self.sink.emit(IdeEvent::WorkspaceEditApplied { id, paths: affected, moves, by_agent });
        }
        Ok(())
    }

    fn backup(&self, roots: &[PathBuf]) -> IdeResult<Record> {
        let bytes = roots.iter().try_fold(0u64, |bytes, path| {
            let size = if fs::symlink_metadata(path).is_ok() { snapshot_bytes(path)? } else { 0 };
            Ok::<_, IdeError>(bytes.saturating_add(size))
        })?;
        if bytes > MAX_HISTORY_BYTES {
            return Err(IdeError::invalid("workspace edit exceeds the 256 MiB recovery snapshot limit"));
        }
        let directory = tempfile::Builder::new().prefix(SNAPSHOT_PREFIX).tempdir()?;
        // Publish the owner path only after acquiring its lock, so another
        // starting process cannot mistake a new snapshot for an abandoned one.
        let owner = tempfile::NamedTempFile::new_in(directory.path())?;
        owner.as_file().lock()?;
        let owner = owner
            .persist_noclobber(directory.path().join("owner.lock"))
            .map_err(|error| IdeError::from(error.error))?;
        let mut paths = Vec::new();
        let keys: Vec<String> = roots.iter().map(|path| path.to_string_lossy().to_lowercase()).collect();
        for (index, path) in roots.iter().enumerate() {
            let named = linked_file(path);
            let backup = match fs::symlink_metadata(path) {
                Ok(_) if spelled_elsewhere(index, roots, &keys) => None,
                Ok(_) => {
                    let backup = directory.path().join(format!("before-{index}"));
                    copy_snapshot(path, &backup)?;
                    Some(backup)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            // Undo may write a hard-linked file in place, and only with bytes that are that file's.
            let file = match (&backup, named) {
                (Some(backup), Some(named)) if holds(path, named, backup) => Some(named),
                _ => None,
            };
            paths.push(SavedPath { path: path.clone(), backup, file });
        }
        let mut documents = Vec::new();
        for id in self.open_documents() {
            self.with_doc(id, |state| {
                if roots.iter().any(|p| text_path(&state.path).is_ok_and(|file| file.starts_with(p))) {
                    documents.push((id, state.clone(), dunce::canonicalize(&state.path).ok()));
                }
                Ok(())
            })?;
        }
        let manifest: Vec<_> = paths
            .iter()
            .map(|saved| {
                (
                    ide_core::IpcPath::from(saved.path.clone()),
                    saved.backup.as_ref().map(|path| ide_core::IpcPath::from(path.clone())),
                )
            })
            .collect();
        fs::write(
            directory.path().join("paths.json"),
            serde_json::to_vec(&manifest).map_err(|error| IdeError::internal(error.to_string()))?,
        )?;
        let bytes = snapshot_bytes(directory.path())?
            .saturating_add(documents.iter().map(|(_, state, _)| u64::from(state.doc.len_utf16()) * 2).sum::<u64>());
        if bytes > MAX_HISTORY_BYTES {
            return Err(IdeError::invalid("workspace edit exceeds the 256 MiB recovery snapshot limit"));
        }
        Ok(Record {
            _owner: owner,
            directory,
            created: SystemTime::now(),
            bytes,
            undone: false,
            paths,
            documents,
            written: Written::new(),
            after: Vec::new(),
            writes: Vec::new(),
        })
    }

    fn preflight(&self, record: &Record, edit: &WorkspaceEdit) -> IdeResult<()> {
        let stage = dunce::canonicalize(record.directory.path())?.join("stage");
        let map = |path: &Path| -> PathBuf {
            let volume = path.ancestors().last().expect("absolute path");
            let key = blake3::hash(volume.as_os_str().as_encoded_bytes()).to_hex();
            stage.join(key.as_str()).join(path.strip_prefix(volume).expect("inside volume"))
        };
        for root in &record.paths {
            if let Some(backup) = &root.backup {
                let target = map(&root.path);
                if fs::symlink_metadata(&target).is_err() {
                    copy_snapshot(backup, &target)?;
                }
            }
        }
        let staged = Documents::new(Arc::new(NullSink), Box::new(|_, _| ide_core::LanguageId::plain_text()));
        staged.set_file_defaults(Arc::unwrap_or_clone(self.file_defaults()));
        let mut seed: Vec<_> = record.documents.iter().map(|(id, state, _)| (*id, state.clone())).collect();
        // Closed files need the original path's encoding/EditorConfig too, not
        // the settings of the temporary staging directory.
        for file in &edit.files {
            if let FileEdit::Edit { path, .. } = file
                && path.is_file()
                && self.by_path(path).is_none()
            {
                let info = self.open(path)?;
                let state = self.with_doc(info.id, |state| Ok(state.clone()));
                self.close(info.id);
                seed.push((info.id, state?));
            }
        }
        for (id, state) in &seed {
            let mut state = state.clone();
            state.path = map(&text_path(&state.path)?);
            state.observed = false;
            let keys = keys_for(&state.path);
            let mut registry = staged.registry.lock();
            for key in &keys {
                registry.by_key.insert(key.clone(), *id);
            }
            let syncable_path = (state.uri.is_none() && !state.binary && !ide_vfs::is_archive_path(&state.path))
                .then(|| state.path.clone());
            registry.docs.insert(*id, RegEntry { slot: Arc::new(Mutex::new(state)), refs: 1, keys, syncable_path });
        }
        let files = edit
            .files
            .iter()
            .map(|file| match file {
                FileEdit::Edit { path, edits, version } => {
                    FileEdit::Edit { path: map(path).into(), edits: edits.clone(), version: *version }
                }
                FileEdit::Create { path, overwrite } => {
                    FileEdit::Create { path: map(path).into(), overwrite: *overwrite }
                }
                FileEdit::Rename { from, to } => FileEdit::Rename { from: map(from).into(), to: map(to).into() },
                FileEdit::Delete { path, recursive } => {
                    FileEdit::Delete { path: map(path).into(), recursive: *recursive }
                }
            })
            .collect();
        staged
            .apply_sequence(&WorkspaceEdit { files, preconditions: Vec::new() }, &mut |_| Ok(()), &mut Written::new())
            .map_err(|mut error| {
                for root in &record.paths {
                    error.message = error
                        .message
                        .replace(&map(&root.path).to_string_lossy().to_string(), &root.path.to_string_lossy());
                }
                error
            })
    }

    fn apply_sequence(
        &self,
        edit: &WorkspaceEdit,
        before_operation: &mut dyn FnMut(usize) -> IdeResult<()>,
        written: &mut Written,
    ) -> IdeResult<()> {
        for (index, file) in edit.files.iter().enumerate() {
            before_operation(index)?;
            match file {
                FileEdit::Edit { path, .. } | FileEdit::Create { path, .. } | FileEdit::Delete { path, .. } => {
                    check_link_parents(path)?;
                }
                FileEdit::Rename { from, to } => {
                    check_link_parents(from)?;
                    check_link_parents(to)?;
                }
            }
            match file {
                FileEdit::Edit { path, edits, .. } => {
                    if fs::symlink_metadata(path)?.file_type().is_symlink() {
                        return Err(IdeError::invalid("cannot edit a symbolic link introduced by a workspace edit"));
                    }
                    let info = self.open(path)?;
                    let result: IdeResult<()> = (|| {
                        // In-place rename restores its temporary typing before the
                        // server request. A dirty flag alone can therefore describe
                        // a buffer whose encoded bytes already match the saved file.
                        let unsaved = self.with_doc(info.id, |state| Ok(state.dirty && differs_from_disk(state)?))?;
                        self.apply_edits(info.id, edits)?;
                        // Do not save unrelated unsaved work as a side effect of a refactoring.
                        if !unsaved {
                            let bytes = self.with_doc(info.id, |state| self.write(info.id, state))?;
                            if let (Some(bytes), Some(file)) = (bytes, file_identity(path)) {
                                written.insert(file, blake3::hash(&bytes));
                            }
                        } else {
                            self.with_doc(info.id, |state| {
                                ide_vfs::encode(&state.doc.text_for_save(), &state.encoding, state.has_bom).map(|_| ())
                            })?;
                        }
                        Ok(())
                    })();
                    self.close(info.id);
                    result?;
                }
                FileEdit::Create { path, overwrite } => {
                    if path.exists() {
                        if !overwrite {
                            return Err(IdeError::new(
                                ErrorKind::AlreadyExists,
                                format!("{} already exists", path.display()),
                            ));
                        }
                        self.check_resource_buffers(path)?;
                        if fs::symlink_metadata(path)?.file_type().is_symlink() {
                            return Err(IdeError::invalid("cannot overwrite a symbolic link in a workspace edit"));
                        }
                        if !path.is_file() {
                            return Err(IdeError::invalid("cannot overwrite a directory"));
                        }
                        ide_vfs::save_text(path, "", "utf-8", false)?;
                        if let Some(file) = file_identity(path) {
                            written.insert(file, blake3::hash(b""));
                        }
                    } else {
                        ide_vfs::create_file(path)?;
                    }
                    self.reload_resource_buffers(&[path.to_path_buf()])?;
                }
                FileEdit::Rename { from, to } => {
                    self.check_resource_buffers(from)?;
                    ide_vfs::rename(from, to)?;
                }
                FileEdit::Delete { path, recursive } => {
                    self.check_resource_buffers(path)?;
                    if fs::symlink_metadata(path)?.is_dir() && !recursive && fs::read_dir(path)?.next().is_some() {
                        return Err(IdeError::invalid("recursive deletion was not requested"));
                    }
                    ide_vfs::delete_permanently(path)?;
                }
            }
        }
        Ok(())
    }

    fn check_resource_buffers(&self, path: &Path) -> IdeResult<()> {
        for id in self.open_documents() {
            self.with_doc(id, |state| {
                if state.dirty && text_path(&state.path)?.starts_with(path) {
                    return Err(IdeError::invalid(format!(
                        "save the unsaved changes in {} before changing its file",
                        state.path.display()
                    )));
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// `scratch` is a folder a crash leaves alone (it holds a `recovery` marker). Paths in `left`
    /// are skipped, and a failure that left a file as it was adds its path (with whether another
    /// file replaced it), so a rollback after it leaves that file alone too. Only the `last` pass
    /// marks the buffers of replaced files as conflicting.
    fn restore(
        &self,
        record: &Record,
        scratch: &Path,
        left: &mut Vec<Left>,
        last: bool,
        written: &mut Written,
    ) -> IdeResult<()> {
        let mut errors = Vec::new();
        let mut out_of_sync = false;
        let mut failed_paths = Vec::new();
        // Two roots may name one entry (`spelled_elsewhere`): clear the spelling without a
        // snapshot first, so recreating the other one is not deleted again.
        let (absent, kept): (Vec<_>, Vec<_>) =
            record.paths.iter().enumerate().partition(|(_, saved)| saved.backup.is_none());
        let skipped: Vec<PathBuf> = left.iter().filter(|left| !left.repair).map(|left| left.path.clone()).collect();
        let replace = |saved: &SavedPath| -> IdeResult<()> {
            match fs::symlink_metadata(&saved.path) {
                Ok(_) => ide_vfs::delete_permanently(&saved.path)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            if let Some(backup) = &saved.backup {
                copy_snapshot(backup, &saved.path)?;
            }
            Ok(())
        };
        let mut in_place_paths = Vec::new();
        for (index, saved) in absent.into_iter().chain(kept) {
            if skipped.contains(&saved.path) {
                continue;
            }
            // Edits write files in place, so a file's other hard links share the change: put it
            // back the same way when it still holds what was written. A file with one link,
            // another file now at the path, or other bytes in the file is replaced.
            let in_place = match (&saved.backup, saved.file) {
                (Some(backup), Some(file)) if linked_file(&saved.path) == Some(file) => {
                    restore_in_place(&saved.path, file, backup, scratch, index, written)
                }
                _ => Ok(false),
            };
            if matches!(in_place, Ok(true)) {
                left.retain(|left| !(left.repair && left.path == saved.path));
            }
            let result = match in_place {
                Ok(true) => {
                    in_place_paths.push(saved);
                    Ok(())
                }
                Err(InPlaceError { error, untouched, replaced }) => {
                    match (saved.file, untouched || replaced || last) {
                        // The opened file holds part of this restore's write, and its bytes are in
                        // the copy: the rollback after it may write it in place again.
                        (Some(file), false) if written.contains_key(&file) => {
                            left.push(Left { path: saved.path.clone(), repair: true, replaced, damaged: true });
                        }
                        // A file found at the path is never replaced, and one the rollback could not
                        // put back keeps the copy, which recover keeps and names.
                        _ => left.push(Left { path: saved.path.clone(), repair: false, replaced, damaged: !untouched }),
                    }
                    Err(error)
                }
                Ok(false) => replace(saved),
            };
            if let Err(error) = result {
                out_of_sync |= error.kind == ErrorKind::OutOfSync;
                failed_paths.push(saved.path.clone());
                errors.push(format!("{}: {error}", saved.path.display()));
            }
        }
        // Another program may have written a file restored in place, through any of its links, while
        // later paths were restored: replace it as main does, which leaves those bytes to the links.
        for saved in in_place_paths {
            let (Some(backup), Some(file)) = (&saved.backup, saved.file) else { continue };
            if file_identity(&saved.path) != Some(file) || fs::read(&saved.path).ok() == fs::read(backup).ok() {
                continue;
            }
            written.remove(&file);
            if let Err(error) = replace(saved) {
                failed_paths.push(saved.path.clone());
                errors.push(format!("{}: {error}", saved.path.display()));
            }
        }
        for (id, before, file) in &record.documents {
            if self.slot(*id).is_err() {
                continue;
            }
            let result = self.with_doc(*id, |state| {
                self.replace_locked(*id, state, &before.doc.text())?;
                state.encoding = before.encoding.clone();
                state.encoding_chosen = before.encoding_chosen;
                state.has_bom = before.has_bom;
                state.doc.set_line_ending(before.doc.line_ending());
                let (mtime, len) =
                    fs::metadata(&state.path).map(|m| (ide_vfs::mtime_ms(&m), m.len())).unwrap_or_default();
                let disk_failed =
                    text_path(&state.path).is_ok_and(|path| failed_paths.iter().any(|failed| path.starts_with(failed)));
                // A restore that a rollback follows leaves the buffers of files it left alone to it.
                // The file the path named when backed up is matched too: another file at it now may be
                // a symlink, and the path may reach its folder through a link (/var on macOS).
                let replaced = last
                    && left.iter().any(|Left { path: left, replaced, .. }| {
                        *replaced
                            && (file.as_ref().is_some_and(|file| file.starts_with(left))
                                || state.path.starts_with(left)
                                || dunce::canonicalize(&state.path).is_ok_and(|path| path.starts_with(left)))
                    });
                let dirty = disk_failed || ((before.dirty || replaced) && differs_from_disk(state)?);
                let disk_conflict = state.disk_conflict;
                state.synced(mtime, len);
                if dirty {
                    // The restored buffer differs from the file: no text of it is known to be clean,
                    // and a warned external change must still stop autosave.
                    state.clean_text = None;
                    state.disk_conflict = disk_conflict;
                }
                self.set_dirty(*id, state, dirty);
                if dirty && replaced {
                    // Another file may be at the path now: autosave must not write the buffer over it.
                    self.disk_conflict(*id, state, fs::metadata(&state.path).ok().as_ref());
                }
                Ok(())
            });
            if let Err(error) = result {
                errors.push(error.to_string());
            }
        }
        // A file may have been opened after the refactoring; its clean buffer must follow undo too.
        let paths: Vec<PathBuf> = self
            .open_documents()
            .into_iter()
            .filter(|id| !record.documents.iter().any(|(saved, _, _)| saved == id))
            .filter_map(|id| self.with_doc(id, |state| Ok(state.path.clone())).ok())
            .filter(|path| {
                text_path(path).is_ok_and(|path| record.paths.iter().any(|saved| path.starts_with(&saved.path)))
            })
            .collect();
        if let Err(error) = self.reload_resource_buffers(&paths) {
            errors.push(error.to_string());
        }
        match errors.is_empty() {
            true => Ok(()),
            false if out_of_sync => Err(IdeError::new(ErrorKind::OutOfSync, errors.join("; "))),
            false => Err(IdeError::internal(errors.join("; "))),
        }
    }

    fn reload_resource_buffers(&self, paths: &[PathBuf]) -> IdeResult<()> {
        for path in paths {
            let Some(id) = self.by_path(path) else { continue };
            if !path.is_file() {
                continue;
            }
            self.with_doc(id, |state| {
                if state.dirty {
                    return Err(stale(path));
                }
                let defaults = self.file_defaults();
                let native_to_ascii = defaults.native_to_ascii_for(path);
                let loaded = if state.encoding_chosen {
                    Self::load_as(path, &state.encoding, native_to_ascii)?
                } else {
                    Self::load_with_defaults(path, &defaults, state.editorconfig.as_ref())?.0
                };
                state.native_to_ascii = native_to_ascii;
                self.replace_locked(id, state, &loaded.text)?;
                state.encoding = loaded.encoding;
                state.has_bom = loaded.has_bom;
                state.synced(loaded.mtime_ms, loaded.source_bytes);
                Ok(())
            })?;
        }
        Ok(())
    }

    fn recover(&self, mut record: Record, error: IdeError, mut left: Vec<Left>) -> IdeError {
        let mut written = std::mem::take(&mut record.written);
        let rollback = self.restore(&record, record.directory.path(), &mut left, true, &mut written);
        if rollback.is_ok() && !left.iter().any(|left| left.damaged) {
            return error;
        }
        let directory = record.directory.keep();
        let rollback = rollback.err().map(|rollback| format!("; rollback failed: {rollback}")).unwrap_or_default();
        IdeError::new(error.kind, format!("{error}{rollback}. Recovery files: {}", directory.display()))
    }

    /// Explicitly release disposable snapshots before an exit that bypasses Drop.
    /// Failed-rollback recovery directories are detached and remain untouched.
    pub fn clear_workspace_edit_history(&self) {
        let _operation = self.operations.lock();
        self.workspace_edits.lock().records.clear();
    }

    /// Refuse to overwrite work made after the refactoring; keep the undo record on failure.
    pub fn undo_workspace_edit(&self, id: u32) -> IdeResult<()> {
        self.workspace_edit_history(id, false)
    }

    pub fn redo_workspace_edit(&self, id: u32) -> IdeResult<()> {
        self.workspace_edit_history(id, true)
    }

    fn workspace_edit_history(&self, id: u32, redo: bool) -> IdeResult<()> {
        let _operation = self.operations.lock();
        let mut history = self.workspace_edits.lock();
        history.prune(SystemTime::now(), MAX_HISTORY_BYTES, MAX_HISTORY_AGE);
        let index = history
            .records
            .iter()
            .position(|(key, _)| *key == id)
            .ok_or_else(|| IdeError::not_found("the refactoring can no longer be undone"))?;
        let record = &history.records[index].1;
        if record.undone != redo {
            return Err(IdeError::invalid("the refactoring is already in the requested history state"));
        }
        let roots = record.paths.iter().map(|p| p.path.clone()).collect::<Vec<_>>();
        self.validate_external_writes(record, &roots)?;
        self.validate_preconditions(&record.after)?;
        let mut current = self.backup(&roots)?;
        fs::write(current.directory.path().join("recovery"), b"history restore in progress")?;
        let _active = ActiveEdit::new(&self.workspace_edit_active);
        let mut left = Vec::new();
        // What this restore writes in place is what the snapshot taken before it may put back.
        current.written = record.written.clone();
        let restored = self.restore(record, current.directory.path(), &mut left, false, &mut current.written);
        if let Err(error) = restored {
            return Err(self.recover(current, error, left));
        }
        current.after = match self.fingerprints(&roots) {
            Ok(after) => after,
            Err(error) => return Err(self.recover(current, error, Vec::new())),
        };
        current.writes = match self.external_writes(&roots) {
            Ok(writes) => writes.into_iter().map(|(id, writes, _)| (id, writes)).collect(),
            Err(error) => return Err(self.recover(current, error, Vec::new())),
        };
        current.undone = !redo;
        current.created = record.created;
        if let Err(error) = fs::remove_file(current.directory.path().join("recovery")) {
            return Err(self.recover(current, error.into(), Vec::new()));
        }
        history.records[index].1 = current;
        history.prune(SystemTime::now(), MAX_HISTORY_BYTES, MAX_HISTORY_AGE);
        Ok(())
    }
}

fn check_link_parents(path: &Path) -> IdeResult<()> {
    for parent in path.ancestors().skip(1) {
        match fs::symlink_metadata(parent) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(IdeError::invalid(format!("workspace edit traverses symbolic link {}", parent.display())));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

type FileIdentity = (u64, u64);

/// The hash of the bytes an operation last wrote into each file it saved, so restoring it later
/// writes in place only a file nobody else wrote since.
type Written = HashMap<FileIdentity, blake3::Hash>;

/// The device and inode of the regular file at `path`. `None` on platforms without a stable
/// file id (Windows), where restoring replaces the file as before.
fn file_identity(path: &Path) -> Option<FileIdentity> {
    identity_of(&fs::symlink_metadata(path).ok().filter(fs::Metadata::is_file)?)
}

/// [`file_identity`] of a file that has other hard links.
fn linked_file(path: &Path) -> Option<FileIdentity> {
    let meta = fs::symlink_metadata(path).ok().filter(fs::Metadata::is_file)?;
    if links(&meta) > 1 { identity_of(&meta) } else { None }
}

fn identity_of(meta: &fs::Metadata) -> Option<FileIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn links(meta: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        1
    }
}

/// A path a restore left alone, so the rollback after it does too.
struct Left {
    path: PathBuf,
    /// The rollback may write it in place again; it stays damaged unless that succeeds.
    repair: bool,
    /// Another file was found at the path.
    replaced: bool,
    /// The opened file could not be put back; its bytes are in the snapshot folder.
    damaged: bool,
}

struct InPlaceError {
    error: IdeError,
    /// The file is as it was: nothing was written, or what was written was put back.
    untouched: bool,
    /// Another file was found at the path.
    replaced: bool,
}

impl<E: Into<IdeError>> From<E> for InPlaceError {
    fn from(error: E) -> Self {
        Self { error: error.into(), untouched: true, replaced: false }
    }
}

/// The file at `path`, read through a handle that is `file`, holds the bytes of `backup`.
fn holds(path: &Path, file: FileIdentity, backup: &Path) -> bool {
    let Ok(mut handle) = fs::File::open(path) else { return false };
    let mut bytes = Vec::new();
    handle.metadata().is_ok_and(|meta| identity_of(&meta) == Some(file))
        && handle.read_to_end(&mut bytes).is_ok()
        && fs::read(backup).is_ok_and(|backup| backup == bytes)
        && file_identity(path) == Some(file)
}

/// Writes `backup` into `file`, the hard-linked file at `path`, so its other links follow.
/// `false` when the opened file has no other link left, for the caller to replace it. The bytes
/// it held are read through the same handle and kept on disk in `scratch`, named after the path's
/// `index` in `paths.json`, before the truncate:
/// a failed write is put back from them, and after a crash they stay there. Another file found
/// at the path is refused and left as it is. Not `ide_vfs::save_file`: the write must use the
/// handle whose identity was checked and the copy belongs in the crash-safe snapshot folder.
fn restore_in_place(
    path: &Path,
    file: FileIdentity,
    backup: &Path,
    scratch: &Path,
    index: usize,
    written: &mut Written,
) -> Result<bool, InPlaceError> {
    use std::io::{Seek, Write};

    let expected = written.remove(&file);

    let replaced = || InPlaceError {
        error: IdeError::new(
            ErrorKind::OutOfSync,
            format!("{} was replaced while it was being restored; it was left as it is", path.display()),
        ),
        untouched: true,
        replaced: true,
    };
    let before = fs::read(backup)?;
    // Nothing to write: a file that can't be opened for writing is not a failure here.
    if file_identity(path) == Some(file) && fs::read(path).is_ok_and(|now| now == before) {
        written.insert(file, blake3::hash(&before));
        return Ok(true);
    }
    // Only a file that still holds what the operation wrote is written in place.
    let Some(expected) = expected else { return Ok(false) };
    // Once restoring a shared file, falling back to replacement on error would split its links.
    let mut handle = fs::OpenOptions::new().read(true).write(true).open(path)?;
    let meta = handle.metadata()?;
    // The path is checked too: a file moved onto it after the open leaves the opened one with
    // fewer links, and must not be replaced as if that one had a single link.
    if identity_of(&meta) != Some(file) || file_identity(path) != Some(file) {
        return Err(replaced());
    }
    if links(&meta) < 2 {
        return Ok(false);
    }
    let mut now = Vec::new();
    handle.read_to_end(&mut now)?;
    if now == before {
        written.insert(file, blake3::hash(&before));
        return Ok(true);
    }
    // Another program wrote the file, through any of its links: main's delete-and-copy leaves
    // those bytes to the other links, so this does too.
    if blake3::hash(&now) != expected {
        return Ok(false);
    }
    let copy = {
        let mut copy = tempfile::Builder::new().prefix(&format!("in-place-{index}-")).tempfile_in(scratch)?;
        copy.write_all(&now)?;
        ide_vfs::sync(copy.as_file(), copy.path())?;
        copy.keep().map_err(|error| error.error)?.1
    };
    // Persists the manifest that maps the copy to its path, the copy's name, the folder's recovery
    // marker and the folder's own name. A temp dir we may not open (mode 0300) only loses the
    // last one's durability.
    let kept = ide_vfs::sync_file(&scratch.join("paths.json"))
        .and_then(|()| ide_vfs::sync_file(scratch))
        .and_then(|()| match scratch.parent().map_or(Ok(()), ide_vfs::sync_file) {
            Err(error) if error.kind == ErrorKind::PermissionDenied => Ok(()),
            synced => synced,
        })
        .map_err(InPlaceError::from)
        .and_then(|()| if file_identity(path) == Some(file) { Ok(()) } else { Err(replaced()) });
    if let Err(error) = kept {
        let _ = fs::remove_file(&copy);
        return Err(error);
    }
    // Read again after the copy was synced: a write in that time is left to the other links too.
    // shortcut: a write between this read and the truncate is lost, as in ide_vfs::save_file.
    let mut again = Vec::new();
    let unchanged = handle.seek(std::io::SeekFrom::Start(0)).and_then(|_| handle.read_to_end(&mut again));
    if unchanged.is_err() || again != now {
        let _ = fs::remove_file(&copy);
        return unchanged.map(|_| false).map_err(InPlaceError::from);
    }
    let mut put = |bytes: &[u8]| -> std::io::Result<()> {
        handle.set_len(0)?;
        handle.seek(std::io::SeekFrom::Start(0))?;
        handle.write_all(bytes)?;
        ide_vfs::sync(&handle, path)
    };
    // Another file moved onto the path during the write is reported like one found before it, and
    // the opened file gets its bytes back: Undo must not record that other file as restored.
    let result = put(&before).map_err(InPlaceError::from).and_then(|()| {
        if file_identity(path) == Some(file) { Ok(()) } else { Err(replaced()) }
    });
    if let Err(error) = result {
        // When putting the bytes back fails too, the copy stays; a failed rollback keeps the
        // folder and names it.
        if put(&now).is_err() {
            // The rollback may write it in place again only while it holds nothing but part of
            // what was written here: a write through another link since is left to recover.
            let mut held = Vec::new();
            let read = handle.seek(std::io::SeekFrom::Start(0)).and_then(|_| handle.read_to_end(&mut held));
            if read.is_ok() && (before.starts_with(&held) || now.starts_with(&held)) {
                written.insert(file, blake3::hash(&held));
            }
            return Err(InPlaceError { untouched: false, ..error });
        }
        let _ = fs::remove_file(&copy);
        return Err(error);
    }
    let _ = fs::remove_file(&copy);
    written.insert(file, blake3::hash(&before));
    Ok(true)
}

/// Snapshot links themselves, including dangling links, instead of their targets.
fn copy_snapshot(from: &Path, to: &Path) -> IdeResult<()> {
    let metadata = fs::symlink_metadata(from)?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if metadata.file_type().is_symlink() {
        let target = fs::read_link(from)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, to)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt;
            if metadata.file_type().is_symlink_dir() {
                std::os::windows::fs::symlink_dir(target, to)?;
            } else {
                std::os::windows::fs::symlink_file(target, to)?;
            }
        }
    } else if metadata.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_snapshot(&entry.path(), &to.join(entry.file_name()))?;
        }
        fs::set_permissions(to, metadata.permissions())?;
    } else if metadata.is_file() {
        fs::copy(from, to)?;
    } else {
        return Err(IdeError::invalid("cannot snapshot a special file"));
    }
    Ok(())
}

