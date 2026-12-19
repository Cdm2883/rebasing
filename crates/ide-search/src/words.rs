//! Files that mention an identifier: the candidates a reference search checks.

use crate::{Overlay, PathFilter, SearchContext, SearchQuery, SearchScope};
use ide_core::{CancellationToken, IdeResult};
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Debug)]
pub struct WordQuery {
    /// Matched as a whole word, case-sensitively.
    pub word: String,
    /// Directory searched (absolute, or relative to the search root).
    pub dir: PathBuf,
    /// File masks never searched (excluded roots, ignored names).
    pub exclude: Vec<String>,
    /// Files returned at most.
    pub limit: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WordFiles {
    pub files: Vec<PathBuf>,
    /// More files matched than `limit`; the search stopped early.
    pub limit_hit: bool,
}

/// Files under `query.dir` containing `query.word` as a whole word, in walk
/// order (unsaved buffers through `overlay`; ignored folders skipped, ignored
/// and hidden files searched, like Find in Files). Stops at `query.limit` files or when cancelled.
pub fn files_with_word(
    root: &std::path::Path,
    query: &WordQuery,
    filter: Option<PathFilter<'_>>,
    overlay: Overlay<'_>,
    cancel: &CancellationToken,
) -> IdeResult<WordFiles> {
    let search = SearchQuery {
        pattern: query.word.clone(),
        is_regex: false,
        case_sensitive: true,
        whole_word: true,
        include: Vec::new(),
        exclude: query.exclude.clone(),
        scope: SearchScope::Directory { path: query.dir.clone().into() },
        max_matches: u32::MAX,
        context: SearchContext::Any,
        include_excluded: false,
        skip_large_files: true,
    };
    let stop = cancel.child_token();
    let found = Mutex::new(WordFiles::default());
    crate::search_filtered(root, &search, filter, overlay, &stop, &|file| {
        let mut found = found.lock().unwrap_or_else(|e| e.into_inner());
        if found.files.len() < query.limit {
            found.files.push(file.path.into_path_buf());
        } else {
            found.limit_hit = true;
            stop.cancel();
        }
    })?;
    Ok(found.into_inner().unwrap_or_else(|e| e.into_inner()))
}

