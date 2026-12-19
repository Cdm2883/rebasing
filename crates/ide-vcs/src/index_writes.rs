//! Identities of index files last written by status, shared with filesystem watchers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::SystemTime;

#[derive(PartialEq, Eq, Clone)]
struct Identity {
    len: u64,
    modified: SystemTime,
}

fn identity(path: &Path) -> Option<Identity> {
    let metadata = path.metadata().ok()?;
    Some(Identity { len: metadata.len(), modified: metadata.modified().ok()? })
}

/// The index as it was when a status run opened it, so the run can tell whether
/// something else rewrote it before its stat-refresh write-back lands.
#[derive(PartialEq, Eq, Clone)]
pub(crate) struct Stamp(Option<Identity>);

pub(crate) fn stamp(path: &Path) -> Stamp {
    Stamp(identity(path))
}

impl Stamp {
    /// Whether the index still has the identity it had when the stamp was taken.
    pub(crate) fn still_holds(&self, path: &Path) -> bool {
        identity(path) == self.0
    }
}

#[derive(Default)]
pub(crate) struct IndexWrites(HashMap<PathBuf, Identity>);

pub(crate) fn lock() -> MutexGuard<'static, IndexWrites> {
    static WRITES: OnceLock<Mutex<IndexWrites>> = OnceLock::new();
    WRITES.get_or_init(Mutex::default).lock().unwrap_or_else(|p| p.into_inner())
}

impl IndexWrites {
    pub(crate) fn record(&mut self, path: &Path) {
        let Ok(path) = path.canonicalize() else { return };
        // Bound memory even when many repositories are opened over the process lifetime.
        if self.0.len() >= 256 && !self.0.contains_key(&path) {
            self.0.clear();
        }
        if let Some(identity) = identity(&path) {
            self.0.insert(path, identity);
        }
    }
}

/// Whether the current index still matches our last status write-back. Retain a
/// match for duplicate watcher notifications; invalidate it on an external write.
pub fn is_own_index_write(path: &Path) -> bool {
    let mut writes = lock();
    let Ok(path) = path.canonicalize() else { return false };
    if let Some(current) = identity(&path)
        && writes.0.get(&path) == Some(&current)
    {
        return true;
    }
    writes.0.remove(&path);
    false
}

