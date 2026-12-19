//! File › Invalidate Caches: caches in use cannot be deleted while projects are
//! open, so (like IDEA) the request is written to a marker file and carried
//! out at the next start, before any project opens.

use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::fs;
use std::path::{Path, PathBuf};

/// Optional parts of the invalidation; the symbol index is always rebuilt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct InvalidateCachesOptions {
    /// Local History of every project.
    pub local_history: bool,
    /// Language server workspaces (jdtls `-data`, …): servers re-import the project.
    pub language_servers: bool,
    /// Build tool sync results (Maven / Gradle) and other per-project caches.
    pub build_caches: bool,
}

const MARKER: &str = "invalidate-caches.json";

/// Data-directory folders removed for `options`.
pub fn cache_dirs(data_dir: &Path, local_data_dir: &Path, options: &InvalidateCachesOptions) -> Vec<PathBuf> {
    let mut dirs = vec![local_data_dir.join("index")];
    if options.local_history {
        dirs.push(data_dir.join("history"));
    }
    if options.language_servers {
        dirs.push(local_data_dir.join("lsp"));
    }
    if options.build_caches {
        dirs.push(local_data_dir.join("cache"));
    }
    // Also invalidate pre-migration caches so a later start cannot revive them.
    if data_dir != local_data_dir {
        dirs.push(data_dir.join("index"));
        if options.language_servers {
            dirs.push(data_dir.join("lsp"));
        }
        if options.build_caches {
            dirs.push(data_dir.join("cache"));
        }
    }
    dirs
}

/// Requests an invalidation at the next start.
pub fn schedule(data_dir: &Path, options: &InvalidateCachesOptions) -> IdeResult<()> {
    let json = serde_json::to_vec(options).map_err(|e| IdeError::internal(e.to_string()))?;
    fs::create_dir_all(data_dir)?;
    ide_vfs::write_atomic(&data_dir.join(MARKER), &json)?;
    Ok(())
}

/// The invalidation waiting for the next start, if any.
pub fn pending(data_dir: &Path) -> Option<InvalidateCachesOptions> {
    let bytes = fs::read(data_dir.join(MARKER)).ok()?;
    Some(serde_json::from_slice(&bytes).unwrap_or_default())
}

pub fn cancel(data_dir: &Path) {
    let _ = fs::remove_file(data_dir.join(MARKER));
}

/// Carries out a scheduled invalidation (call at start-up, before projects
/// open). Returns the folders removed.
pub fn apply_pending(data_dir: &Path, local_data_dir: &Path) -> Vec<PathBuf> {
    let Some(options) = pending(data_dir) else { return Vec::new() };
    cancel(data_dir);
    let mut removed = Vec::new();
    for dir in cache_dirs(data_dir, local_data_dir, &options) {
        match fs::remove_dir_all(&dir) {
            Ok(()) => removed.push(dir),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!("invalidate caches: cannot remove {}: {e}", dir.display()),
        }
    }
    removed
}

