//! The files of a search scope, for analyses that read whole files
//! (Inspect Code, Locate Duplicates, Structural Search).

use crate::engine::{rel_path, roots, walk_files};
use crate::{FileMask, PathFilter, SearchScope};
use ide_core::{CancellationToken, IdeResult};
use ignore::WalkState;
use std::path::PathBuf;
use std::sync::mpsc;

/// How many files a walker thread buffers before sending them to the collector.
const BATCH: usize = 256;

/// A file in a scope with its `/`-separated project-relative path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeFile {
    pub path: PathBuf,
    pub rel_path: String,
}

/// Lists the files of `scope` under `root` the way Find in Files walks them
/// (ignored folders and `.git` skipped; ignored and hidden files kept), filtered by
/// `mask` and `filter`, sorted by relative path. Explicitly listed files are
/// kept even when they do not exist on disk (unsaved buffers). Returns what was
/// found so far when cancelled.
pub fn scope_files(
    root: &std::path::Path,
    scope: &SearchScope,
    mask: &FileMask,
    filter: Option<PathFilter<'_>>,
    cancel: &CancellationToken,
) -> IdeResult<Vec<ScopeFile>> {
    let pattern = scope.pattern()?;
    let keep = |rel: &str| {
        mask.matches(rel) && pattern.as_ref().is_none_or(|p| p.matches(rel)) && filter.is_none_or(|f| f(rel))
    };
    let mut files = Vec::new();
    let mut on_disk = Vec::new();
    for path in roots(root, scope)? {
        if !path.exists() && matches!(scope, SearchScope::Files { .. }) {
            let rel = rel_path(root, &path);
            if keep(&rel) {
                files.push(ScopeFile { path, rel_path: rel });
            }
        } else {
            on_disk.push(path);
        }
    }
    let (tx, rx) = mpsc::channel::<Vec<ScopeFile>>();
    walk_files(
        &on_disk,
        true,
        &|path| mask.has_directory_exclusions() && mask.excludes_dir(&rel_path(root, path)),
        || {
            let keep = &keep;
            let mut batch = Batch { tx: tx.clone(), files: Vec::with_capacity(BATCH) };
            Box::new(move |path| {
                if cancel.is_cancelled() {
                    return WalkState::Quit;
                }
                let rel = rel_path(root, path);
                if keep(&rel) {
                    batch.files.push(ScopeFile { path: path.to_path_buf(), rel_path: rel });
                    if batch.files.len() >= BATCH && batch.tx.send(std::mem::take(&mut batch.files)).is_err() {
                        return WalkState::Quit;
                    }
                }
                WalkState::Continue
            })
        },
    );
    drop(tx);
    for batch in rx {
        files.extend(batch);
    }
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    files.dedup_by(|a, b| a.path == b.path);
    Ok(files)
}

/// Per-walker-thread buffer; the remainder is sent when the walker drops the visitor.
struct Batch {
    tx: mpsc::Sender<Vec<ScopeFile>>,
    files: Vec<ScopeFile>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        if !self.files.is_empty() {
            let _ = self.tx.send(std::mem::take(&mut self.files));
        }
    }
}

