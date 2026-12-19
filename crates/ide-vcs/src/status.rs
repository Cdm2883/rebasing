//! Working tree status via gitoxide (parallel index refresh + dirwalk).

use crate::repo::{gx, to_string};
use crate::{ChangeKind, FileStatus, Repo};
use gix::status::index_worktree::Item as WtItem;
use gix::status::plumbing::index_as_worktree::{Change as WtChange, EntryStatus};
use ide_core::IdeResult;
use ide_core::ignored::IgnoredNames;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Entry {
    staged: Option<ChangeKind>,
    unstaged: Option<ChangeKind>,
    renamed_from: Option<String>,
}

pub(crate) fn status(r: &Repo) -> IdeResult<Vec<FileStatus>> {
    r.check_valid()?;
    let ignored = r.ignored.read().unwrap_or_else(|p| p.into_inner()).clone();
    // gitoxide stops at the first IO error (a directory it may not read), where git warns
    // and lists the rest: git answers then.
    let (map, conflicts) = if r.cli_status.load(std::sync::atomic::Ordering::Acquire) {
        cli_status(r, &ignored)?
    } else {
        gix_status(r, &ignored).or_else(|e| {
            if r.is_stale() {
                return Err(e);
            }
            tracing::debug!("status via gitoxide failed, asking git: {}", e.message);
            cli_status(r, &ignored)
        })?
    };
    Ok(drop_line_ending_only(r, collect(r, &ignored, map, conflicts)))
}

/// Drops working-tree entries whose only difference from the index is the line endings: their
/// size changed, so `git status` lists them, while `git diff` is empty and `git add` leaves the
/// index untouched, because the clean conversion writes the same text back. The Commit view
/// would offer a change that commits nothing (#9342).
///
/// A candidate is a modified file with a CR in it whose text, with CRLF read as LF, is the
/// index's blob; only those are put to one `git diff --numstat`, which applies the repository's
/// attributes and filters to decide. Without a candidate (the usual case, even with many edits)
/// no process runs. Restricted Mode skips the check, as the comparison runs the clean filters.
fn drop_line_ending_only(r: &Repo, rows: Vec<FileStatus>) -> Vec<FileStatus> {
    if !crate::execution_allowed() {
        return rows;
    }
    let candidates = line_ending_candidates(r, &rows);
    if candidates.is_empty() {
        return rows;
    }
    let mut args = vec![
        // The comparison must not refresh and write the index: that write is not ours to the
        // watcher and would schedule another refresh (#4792).
        "-c",
        "diff.autoRefreshIndex=false",
        "--literal-pathspecs",
        "diff",
        "--numstat",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=all",
        "--",
    ];
    args.extend(candidates.iter().map(String::as_str));
    let out = match crate::cli::run_raw_env(r.root(), &args, None, &read_only()) {
        Ok(out) if out.code == Some(0) => out,
        _ => return rows,
    };
    let differs: HashSet<String> = out
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|record| {
            let text = std::str::from_utf8(record).ok()?;
            let mut fields = text.splitn(3, '\t');
            fields.next()?;
            fields.next()?;
            fields.next().map(str::to_owned)
        })
        .collect();
    rows.into_iter()
        .filter_map(|mut row| {
            if !candidates.contains(&row.rel_path) || differs.contains(&row.rel_path) {
                return Some(row);
            }
            // A partially staged file keeps its staged side; only the worktree side goes.
            row.unstaged = None;
            row.staged.is_some().then_some(row)
        })
        .collect()
}

/// The worktree-modified rows whose file, with CRLF read as LF, hashes to the index entry's blob.
fn line_ending_candidates(r: &Repo, rows: &[FileStatus]) -> HashSet<String> {
    let modified: Vec<&FileStatus> = rows.iter().filter(|f| f.unstaged == Some(ChangeKind::Modified)).collect();
    if modified.is_empty() {
        return HashSet::new();
    }
    let Ok(repo) = r.gix() else { return HashSet::new() };
    let Ok(index) = repo.index_or_empty() else { return HashSet::new() };
    modified
        .into_iter()
        .filter(|row| {
            let Some(entry) = index.entry_by_path_and_stage(
                gix::bstr::BStr::new(row.rel_path.as_bytes()),
                gix::index::entry::Stage::Unconflicted,
            ) else {
                return false;
            };
            if !matches!(entry.mode, gix::index::entry::Mode::FILE | gix::index::entry::Mode::FILE_EXECUTABLE) {
                return false;
            }
            let Ok(mut bytes) = std::fs::read(r.root().join(&row.rel_path)) else { return false };
            if !bytes.contains(&b'\r') {
                return false;
            }
            gix::objs::compute_hash(entry.id.kind(), gix::objs::Kind::Blob, crlf_to_lf(&mut bytes))
                .is_ok_and(|id| id == entry.id)
        })
        .map(|row| row.rel_path.clone())
        .collect()
}

// The write cursor never passes the read cursor, so the hash needs no second file-sized buffer.
fn crlf_to_lf(bytes: &mut [u8]) -> &[u8] {
    let mut write = 0;
    for read in 0..bytes.len() {
        let byte = bytes[read];
        if byte == b'\r' && bytes.get(read + 1) == Some(&b'\n') {
            continue;
        }
        bytes[write] = byte;
        write += 1;
    }
    &bytes[..write]
}

/// Git-ignored working-tree entries, with ignored directories reported as one entry each.
pub(crate) fn ignored_files(r: &Repo) -> IdeResult<Vec<FileStatus>> {
    r.check_valid()?;
    let ignored = r.ignored.read().unwrap_or_else(|p| p.into_inner()).clone();
    let overrides = crate::cli::filter_overrides(r.root(), &ide_core::CancellationToken::new())?;
    let mut args: Vec<&str> = overrides.iter().map(String::as_str).collect();
    args.extend([
        "status",
        "--porcelain=v2",
        "-z",
        "--untracked-files=normal",
        "--ignored=matching",
        "--no-renames",
        "--ignore-submodules=all",
    ]);
    let output = crate::cli::run_env(r.root(), &args, None, &read_only())?;
    Ok(output
        .stdout
        .split(|b| *b == 0)
        .filter_map(|record| std::str::from_utf8(record.strip_prefix(b"! ")?).ok())
        .filter(|rel| !rel.is_empty() && !ignored.is_ignored_path(rel))
        .map(|rel| FileStatus {
            path: r.abs_path(rel).into(),
            rel_path: rel.into(),
            staged: None,
            unstaged: Some(ChangeKind::Ignored),
            renamed_from: None,
            dir: rel.ends_with('/'),
        })
        .collect())
}

/// Status of `paths` only (repository-relative, `/`-separated): the dirty-scope refresh.
///
/// A watcher batch touches a few files, and the full status walks the whole tree; git's own
/// pathspec filtering keeps that batch proportional to what changed. An empty list is the
/// full status, so a caller that lost the paths still gets a correct answer.
///
/// Answered in process like the full read: starting `git` for a handful of paths costs more
/// than the status itself (a process is ~180 ms on Windows, where the walk of one path is
/// under 20 ms). Scoped reads leave the index untouched. Restricted Mode keeps asking git
/// with repository clean/process filters disabled. Git also answers when the in-process
/// read fails, as for the full read.
pub(crate) fn status_paths(r: &Repo, paths: &[String]) -> IdeResult<Vec<FileStatus>> {
    r.check_valid()?;
    // Pathspecs always take `/`, and a path that *is* the repository root names everything: both
    // matter, because `Repo::status_paths` hands over paths as the platform spells them.
    let patterns: Vec<String> =
        paths.iter().map(|path| path.replace('\\', "/")).filter(|path| !path.is_empty()).collect();
    if patterns.is_empty() {
        return status(r);
    }
    let ignored = r.ignored.read().unwrap_or_else(|p| p.into_inner()).clone();
    let (map, conflicts) = if !crate::execution_allowed() || r.cli_status.load(std::sync::atomic::Ordering::Acquire) {
        cli_status_paths(r, &ignored, &patterns)?
    } else {
        gix_entries(r, &ignored, &patterns).or_else(|e| {
            if r.is_stale() {
                return Err(e);
            }
            tracing::debug!("scoped status via gitoxide failed, asking git: {}", e.message);
            cli_status_paths(r, &ignored, &patterns)
        })?
    };
    Ok(drop_line_ending_only(r, collect(r, &ignored, map, conflicts)))
}

fn collect(
    r: &Repo,
    ignored: &IgnoredNames,
    map: BTreeMap<String, Entry>,
    conflicts: HashSet<String>,
) -> Vec<FileStatus> {
    let mut disk = r.gix().ok().and_then(|repo| DiskSpelling::new(&repo));
    map.into_iter()
        .filter(|(_, e)| e.staged.is_some() || e.unstaged.is_some())
        // Ignored names mean "the IDE treats these as nonexistent": hide their tracked
        // changes too, not just untracked hits above. Conflicts stay visible so merges
        // cannot stall on a file the user cannot see.
        .filter(|(rel, _)| conflicts.contains(rel) || !ignored.is_ignored_path(rel))
        .map(|(rel, mut e)| {
            if conflicts.contains(&rel) {
                e.staged = None;
                e.renamed_from = None;
                e.unstaged = Some(ChangeKind::Conflicted);
            }
            let untracked = e.unstaged == Some(ChangeKind::Untracked);
            let path = disk.as_mut().and_then(|disk| disk.spell(r.root(), &rel, untracked));
            FileStatus {
                path: r.abs_path(path.as_deref().unwrap_or(&rel)).into(),
                rel_path: rel,
                staged: e.staged,
                unstaged: e.unstaged,
                renamed_from: e.renamed_from,
                dir: false,
            }
        })
        .collect()
}

/// Spells repository paths the way the disk does, so that the tree, tabs and editors (which use
/// the disk's names) find a file's status: after a case-only rename on a disk that ignores case,
/// and for names Git precomposes that the disk holds decomposed.
struct DiskSpelling {
    ignore_case: bool,
    precompose: bool,
    /// Directory → its entries' names by the key Git matches them with.
    dirs: HashMap<PathBuf, HashMap<String, String>>,
}

impl DiskSpelling {
    fn new(repo: &gix::Repository) -> Option<Self> {
        let ignore_case = crate::repo::ignores_case(repo);
        let precompose = crate::repo::precomposes_unicode(repo);
        (ignore_case || precompose).then(|| Self { ignore_case, precompose, dirs: HashMap::new() })
    }

    /// `rel` as spelled on disk, `None` when it already is (or isn't there). Git spells tracked
    /// paths as the index does, and untracked ones as the disk does but precomposed.
    fn spell(&mut self, root: &Path, rel: &str, untracked: bool) -> Option<String> {
        let (ignore_case, precompose) = (self.ignore_case, self.precompose);
        let case_may_differ = ignore_case && !untracked;
        let composition_may_differ = precompose && !rel.is_ascii();
        if !case_may_differ && !composition_may_differ {
            return None;
        }
        let key = |name: &str| {
            let name = if precompose { gix::utils::str::precompose(name.into()) } else { name.into() };
            if ignore_case { name.to_ascii_lowercase() } else { name.into_owned() }
        };
        let mut dir = root.to_path_buf();
        let mut parts: Vec<String> = Vec::new();
        let mut changed = false;
        let mut rest = rel.split('/').filter(|s| !s.is_empty());
        for part in rest.by_ref() {
            let names = self.dirs.entry(dir.clone()).or_insert_with(|| {
                std::fs::read_dir(&dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .map(|name| (key(&name), name))
                    .collect()
            });
            let Some(name) = names.get(&key(part)).cloned() else {
                parts.push(part.to_owned());
                break;
            };
            changed |= name != part;
            dir.push(&name);
            parts.push(name);
        }
        parts.extend(rest.map(str::to_owned));
        changed.then(|| parts.join("/"))
    }
}

type Entries = (BTreeMap<String, Entry>, HashSet<String>);

/// How a staged deletion and addition pair up into the rename status reports as `renamed_from`.
pub(crate) fn staged_renames() -> gix::status::tree_index::TrackRenames {
    gix::status::tree_index::TrackRenames::Given(gix::diff::Rewrites::default())
}

/// Stat checks for a work tree on a network share: mtime and size only.
///
/// A share's index is usually written by git on the server too, whose inode, owner and change
/// time never match what Windows reports for the same file (inode 0, creation time). Every
/// tracked file would then fail the stat check and be read in full to compare its content,
/// over the network, on each status; and the index written back would fail the same way for
/// git on the server.
const NETWORK_STAT_CONFIG: [(&str, &str); 2] = [("core.checkStat", "minimal"), ("core.trustCTime", "false")];

fn on_network(r: &Repo) -> bool {
    ide_core::network_path::is_network_path(r.root())
}

// The path alone cannot distinguish a mounted share from a local volume on macOS.
#[cfg(target_os = "macos")]
fn local_volume(root: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(root.as_os_str().as_bytes()) else { return false };
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: path is NUL-terminated and statfs initializes info on success.
    unsafe {
        libc::statfs(path.as_ptr(), info.as_mut_ptr()) == 0 && info.assume_init().f_flags & libc::MNT_LOCAL as u32 != 0
    }
}

fn gix_status(r: &Repo, ignored: &IgnoredNames) -> IdeResult<Entries> {
    gix_entries(r, ignored, &[])
}

/// Index↔working tree and tree↔index changes, limited to `patterns` (all paths when empty).
fn gix_entries(r: &Repo, ignored: &IgnoredNames, patterns: &[String]) -> IdeResult<Entries> {
    let mut repo = r.gix()?;
    if on_network(r) {
        use gix::config::tree::{Core, Key};
        let mut config = repo.config_snapshot_mut();
        let keys: [&'static dyn Key; 2] = [&Core::CHECK_STAT, &Core::TRUST_C_TIME];
        for (key, (_, value)) in keys.into_iter().zip(NETWORK_STAT_CONFIG) {
            if let Err(e) = config.set_value(key, value) {
                tracing::debug!("{}: {e}", key.logical_name());
            }
        }
        config.commit().map_err(gx)?;
    }
    let mut map: BTreeMap<String, Entry> = BTreeMap::new();
    let mut conflicts: HashSet<String> = HashSet::new();

    // Stamp before status can read the index: stamping after the load could capture
    // an external `git switch`, `add` or commit's new index and allow the stale
    // snapshot to overwrite it. A change between the stamp and the read only skips
    // one stat refresh, which is safe.
    let index_path = repo.index_path();
    let writeback_stamp = patterns.is_empty().then(|| crate::index_writes::stamp(&index_path));
    let platform = repo
        .status(gix::progress::Discard)
        .map_err(gx)?
        .untracked_files(gix::status::UntrackedFiles::Files)
        .index_worktree_rewrites(None)
        .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
        .tree_index_track_renames(staged_renames());
    // On local macOS volumes, parallel stat calls beyond six workers cost both
    // CPU and wall time. Leave remote mounts and pathspec reads alone.
    #[cfg(target_os = "macos")]
    let platform = if patterns.is_empty()
        && let Ok(available) = std::thread::available_parallelism()
        && available.get() > 6
    {
        let available = available.get();
        // One snapshot sizes the cap and feeds the status read.
        let index = repo.index_or_empty().map_err(gx)?;
        // With at most min(available, 11) entries gitoxide starts fewer than six workers; a cap could only add some.
        let cap = index.entries().len() > available.min(11) && local_volume(r.root());
        platform.index(gix::worktree::IndexPersistedOrInMemory::Persisted(index)).index_worktree_options_mut(|opts| {
            if cap {
                opts.thread_limit = Some(6);
            }
        })
    } else {
        platform
    };
    // Literal pathspecs, as the Git command line runs these with `--literal-pathspecs`: a `*`
    // or `[` in a file name names that file, not a pattern. A path naming a folder still
    // covers what is below it (gitoxide matches the prefix at a `/`).
    let pathspec: Vec<gix::bstr::BString> =
        patterns.iter().map(|pattern| format!(":(literal){pattern}").into()).collect();
    let mut iter = platform.into_iter(pathspec).map_err(gx)?;
    for item in iter.by_ref() {
        let item = item.map_err(gx)?;
        match item {
            gix::status::Item::IndexWorktree(wt) => match wt {
                WtItem::Modification { rela_path, status, .. } => {
                    let path = to_string(rela_path.as_ref());
                    let kind = match status {
                        EntryStatus::Conflict { .. } => {
                            conflicts.insert(path.clone());
                            ChangeKind::Conflicted
                        }
                        EntryStatus::Change(WtChange::Removed) => ChangeKind::Deleted,
                        EntryStatus::Change(WtChange::SubmoduleModification(sub))
                            if untracked_only(&repo, &rela_path, &sub)? =>
                        {
                            continue;
                        }
                        // `content_change` is `None` when only the executable bit changed:
                        // still a modification `git status` lists and `git commit` records.
                        EntryStatus::Change(_) => ChangeKind::Modified,
                        EntryStatus::IntentToAdd => ChangeKind::Added,
                        EntryStatus::NeedsUpdate(_) => continue,
                    };
                    map.entry(path).or_default().unstaged = Some(kind);
                }
                WtItem::DirectoryContents { entry, .. } => {
                    if entry.status != gix::dir::entry::Status::Untracked {
                        continue;
                    }
                    let mut path = to_string(entry.rela_path.as_ref());
                    if ignored.is_ignored_path(&path) {
                        continue;
                    }
                    if entry.disk_kind.is_some_and(|k| k.is_dir()) && !path.ends_with('/') {
                        path.push('/');
                    }
                    map.entry(path).or_default().unstaged = Some(ChangeKind::Untracked);
                }
                WtItem::Rewrite { dirwalk_entry, .. } => {
                    // Rewrites are disabled for index↔worktree, but stay correct if git config enables them.
                    let path = to_string(dirwalk_entry.rela_path.as_ref());
                    map.entry(path).or_default().unstaged = Some(ChangeKind::Untracked);
                }
            },
            gix::status::Item::TreeIndex(change) => {
                use gix::diff::index::ChangeRef;
                match change {
                    ChangeRef::Addition { location, .. } => {
                        map.entry(to_string(location.as_ref())).or_default().staged = Some(ChangeKind::Added);
                    }
                    ChangeRef::Deletion { location, .. } => {
                        map.entry(to_string(location.as_ref())).or_default().staged = Some(ChangeKind::Deleted);
                    }
                    ChangeRef::Modification { location, .. } => {
                        map.entry(to_string(location.as_ref())).or_default().staged = Some(ChangeKind::Modified);
                    }
                    ChangeRef::Rewrite { source_location, location, copy, .. } => {
                        let e = map.entry(to_string(location.as_ref())).or_default();
                        if copy {
                            e.staged = Some(ChangeKind::Added);
                        } else {
                            e.staged = Some(ChangeKind::Renamed);
                            e.renamed_from = Some(to_string(source_location.as_ref()));
                        }
                    }
                }
            }
        }
    }
    // A scoped scan cannot detect same-size edits outside its pathspec whose mtimes match the
    // index's clock tick. Rewriting the index now would make those entries look clean.
    // Gitoxide's index writer omits resolve-undo data. Keep those saved conflicts.
    // Serialize write-back and identity capture with watcher queries.
    if let Some(opened) = writeback_stamp
        && let Some(mut outcome) = iter.into_outcome()
        && outcome.has_changes()
        && outcome.worktree_index.resolve_undo().is_none()
    {
        let mut writes = crate::index_writes::lock();
        // Another process rewrote the index while this status run was reading it
        // (a branch switch rewriting thousands of worktree files is the usual case).
        // Writing the stale snapshot back would restore the previous branch's tree,
        // so drop the refresh and let the next status re-read the current index.
        if opened.still_holds(&index_path) {
            match outcome.write_changes() {
                Some(Ok(_)) => writes.record(&index_path),
                Some(Err(e)) => tracing::debug!("could not write refreshed index: {e}"),
                None => {}
            }
        } else {
            tracing::debug!("index changed during status; skipping the stat refresh write-back");
        }
    }

    Ok((map, conflicts))
}

/// A submodule's untracked files belong to its own changes, not the parent's gitlink (#9092).
/// `check_dirty` stops at the first hit. If that's untracked, check for tracked edits too,
/// without walking untracked files again or collecting a full diff for every submodule.
fn untracked_only(repo: &gix::Repository, path: &gix::bstr::BString, sub: &gix::submodule::Status) -> IdeResult<bool> {
    if sub.checked_out_head_id != sub.index_id
        || !matches!(sub.changes.as_deref(),
            Some([gix::status::Item::IndexWorktree(WtItem::DirectoryContents { entry, .. })])
                if entry.status == gix::dir::entry::Status::Untracked)
    {
        return Ok(false);
    }
    let Some(mut modules) = repo.submodules().map_err(gx)? else { return Ok(false) };
    let Some(module) = modules.find(|m| m.path().is_ok_and(|p| p == *path)) else { return Ok(false) };
    let tracked = module.status(gix::submodule::config::Ignore::Untracked, true).map_err(gx)?;
    Ok(tracked.is_dirty() == Some(false))
}

/// Keeps `git status` from rewriting the index with refreshed stat data. Such a write is not
/// one of ours to the watcher, so it would schedule another refresh, which runs git again (#4792).
fn read_only() -> [(&'static str, &'static std::ffi::OsStr); 1] {
    [("GIT_OPTIONAL_LOCKS", std::ffi::OsStr::new("0"))]
}

/// `-c` options for [`NETWORK_STAT_CONFIG`] when the work tree is on a network share.
fn network_args(r: &Repo) -> Vec<String> {
    if !on_network(r) {
        return Vec::new();
    }
    NETWORK_STAT_CONFIG.iter().flat_map(|(key, value)| ["-c".to_owned(), format!("{key}={value}")]).collect()
}

/// Runs `git status`; when rename detection needs a blob that cannot be fetched (Restricted Mode
/// sets `GIT_NO_LAZY_FETCH`, or the promisor remote is unreachable), retries once without it.
/// The message is stable because `cli::command` pins `LC_ALL=C`.
fn run_status(r: &Repo, mut args: Vec<&str>) -> IdeResult<crate::cli::Output> {
    let out = crate::cli::run_raw_env(r.root(), &args, None, &read_only())?;
    if out.code == Some(0) {
        return Ok(out);
    }
    if String::from_utf8_lossy(&out.stderr).contains("promisor remote") {
        let at = args.iter().position(|a| *a == "status").map_or(args.len(), |i| i + 1);
        args.insert(at, "--no-renames");
        return crate::cli::run_env(r.root(), &args, None, &read_only());
    }
    Err(crate::cli::failure(&args, &out.stderr, &out.stdout, out.code))
}

/// `git status --porcelain=v2`: what git lists, unreadable directories skipped.
/// In Restricted Mode git compares content without the repository's clean/process
/// filters and doesn't ask submodules for their own status (which runs their config).
fn cli_status(r: &Repo, ignored: &IgnoredNames) -> IdeResult<Entries> {
    let overrides = crate::cli::filter_overrides(r.root(), &ide_core::CancellationToken::new())?;
    let mut args: Vec<&str> = overrides.iter().map(String::as_str).collect();
    let network = network_args(r);
    args.extend(network.iter().map(String::as_str));
    args.extend(["status", "--porcelain=v2", "-z", "--untracked-files=all"]);
    if !crate::execution_allowed() {
        args.push("--ignore-submodules=dirty");
    }
    let out = run_status(r, args)?;
    Ok(parse_porcelain_v2(&String::from_utf8_lossy(&out.stdout), ignored))
}

/// `git status` for `paths` only, parsed and filtered like the full one. `--literal-pathspecs`
/// keeps a `*` or `[` in a file name from being read as a pattern.
fn cli_status_paths(r: &Repo, ignored: &IgnoredNames, paths: &[String]) -> IdeResult<Entries> {
    let overrides = crate::cli::filter_overrides(r.root(), &ide_core::CancellationToken::new())?;
    let mut args: Vec<&str> = overrides.iter().map(String::as_str).collect();
    let network = network_args(r);
    args.extend(network.iter().map(String::as_str));
    args.extend(["--literal-pathspecs", "status", "--porcelain=v2", "-z", "--untracked-files=all"]);
    if !crate::execution_allowed() {
        args.push("--ignore-submodules=dirty");
    }
    args.push("--");
    args.extend(paths.iter().map(String::as_str));
    let out = run_status(r, args)?;
    Ok(parse_porcelain_v2(&String::from_utf8_lossy(&out.stdout), ignored))
}

fn parse_porcelain_v2(out: &str, ignored: &IgnoredNames) -> Entries {
    let kind = |c: u8| match c {
        b'M' | b'T' => Some(ChangeKind::Modified),
        b'A' | b'C' => Some(ChangeKind::Added),
        b'D' => Some(ChangeKind::Deleted),
        b'R' => Some(ChangeKind::Renamed),
        _ => None,
    };
    let mut map: BTreeMap<String, Entry> = BTreeMap::new();
    let mut conflicts: HashSet<String> = HashSet::new();
    let mut records = out.split('\0');
    while let Some(record) = records.next() {
        let (tag, rest) = record.split_once(' ').unwrap_or((record, ""));
        match tag {
            // `1 XY sub mH mI mW hH hI path`, `2 … Xscore path` + NUL + the original path.
            "1" | "2" => {
                let fields = if tag == "1" { 8 } else { 9 };
                let mut parts = rest.splitn(fields, ' ');
                let xy = parts.next().unwrap_or("..").as_bytes();
                let sub = parts.next();
                let Some(path) = parts.nth(fields - 3) else { continue };
                // S..U has only untracked content. The parent may still have a staged gitlink.
                let worktree = xy.get(1).copied().filter(|&c| c != b'M' || sub != Some("S..U")).and_then(kind);
                let e = map.entry(path.to_owned()).or_default();
                e.staged = xy.first().copied().and_then(kind);
                // Intent to add shows as `.A`. Git pairs an intent-to-add file with a deleted one
                // as a worktree rename (`.R`), which gitoxide (worktree renames off) reports as
                // an addition and a deletion. The deleted source may get its own record too.
                e.unstaged = match worktree {
                    Some(ChangeKind::Renamed) => Some(ChangeKind::Added),
                    other => other.or(e.unstaged),
                };
                if tag == "2" {
                    let from = records.next().unwrap_or_default();
                    if e.staged == Some(ChangeKind::Renamed) {
                        e.renamed_from = Some(from.to_owned());
                    }
                    if worktree == Some(ChangeKind::Renamed) {
                        map.entry(from.to_owned()).or_default().unstaged = Some(ChangeKind::Deleted);
                    }
                }
            }
            // `u XY sub m1 m2 m3 mW h1 h2 h3 path`
            "u" => {
                if let Some(path) = rest.splitn(10, ' ').nth(9) {
                    conflicts.insert(path.to_owned());
                    map.entry(path.to_owned()).or_default().unstaged = Some(ChangeKind::Conflicted);
                }
            }
            "?" if !rest.is_empty() && !ignored.is_ignored_path(rest) => {
                map.entry(rest.to_owned()).or_default().unstaged = Some(ChangeKind::Untracked);
            }
            _ => {}
        }
    }
    (map, conflicts)
}


