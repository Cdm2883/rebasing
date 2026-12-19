//! Immutable commit metadata, persisted by object id. Ref decorations and graph
//! projections are deliberately never cached as commit metadata.

use crate::Commit;
use crate::repo::{commit_encoding, commit_text, gx, to_string};
use gix::ObjectId;
use gix::bstr::ByteSlice;
use ide_core::IdeResult;
use redb::{Database, ReadOnlyTable, ReadableDatabase, TableDefinition};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::SystemTime;

// v3: summaries follow git's subject (the first paragraph on one line), not the first line.
// v4 and messages v2: text is decoded from the encoding the commit names, not always UTF-8.
pub(crate) const COMMITS: TableDefinition<&str, &[u8]> = TableDefinition::new("summaries-v4");
const STALE_COMMITS: [TableDefinition<&str, &[u8]>; 2] =
    [TableDefinition::new("summaries-v2"), TableDefinition::new("summaries-v3")];
const MESSAGES: TableDefinition<&str, &str> = TableDefinition::new("messages-v2");
const STALE_MESSAGES: TableDefinition<&str, &str> = TableDefinition::new("messages-v1");
const MAX_MEMORY_COMMITS: usize = 4096;
const MAX_MEMORY_MESSAGES: usize = 1024;
const MAX_DIRTY_BATCH: usize = 16_384;
/// redb's page cache, which otherwise grows to 1 GiB per repository. Hot commits are already
/// kept in `memory`.
const DB_CACHE_BYTES: usize = 32 * 1024 * 1024;

pub(crate) struct IndexedRow {
    pub id: ObjectId,
    pub graph_parents: Vec<ObjectId>,
    pub on_current_branch: bool,
    pub history_path: Option<String>,
    pub merge_time_secs: i64,
}

pub(crate) struct IndexedView {
    pub rows: Vec<IndexedRow>,
    pub positions: HashMap<ObjectId, usize>,
}
impl IndexedView {
    pub fn new(mut rows: Vec<IndexedRow>) -> Self {
        let mut positions = HashMap::with_capacity(rows.len());
        let mut latest = i64::MIN;
        // Compute priority across the whole log so it stays the same on every page.
        for (i, row) in rows.iter_mut().enumerate().rev() {
            latest = latest.max(row.merge_time_secs);
            row.merge_time_secs = latest;
            positions.insert(row.id, i);
        }
        Self { rows, positions }
    }
}

type NodeEntry = (Vec<ObjectId>, i64);

#[derive(Default)]
pub(crate) struct LogIndex {
    opened: bool,
    db: Option<Arc<Database>>,
    memory: HashMap<ObjectId, Arc<Commit>>,
    messages: HashMap<ObjectId, String>,
    dirty: Vec<Arc<Commit>>,
    dirty_messages: Vec<(String, String)>,
    pub head: Option<(ObjectId, Option<SystemTime>)>,
    pub reachable: HashSet<ObjectId>,
    pub views: HashMap<String, Arc<IndexedView>>,
    pub nodes: HashMap<ObjectId, NodeEntry>,
    pub shallow: HashSet<ObjectId>,
    /// `.mailmap` as of `mailmap_stamp`: kept out of the caches, so an edit shows on the next
    /// Log refresh without a restart.
    mailmap: gix::mailmap::Snapshot,
    mailmap_stamp: Vec<(PathBuf, Option<(SystemTime, u64)>)>,
    /// Bumped when the mailmap is reloaded: views filtered by author belong to one mapping.
    pub mailmap_generation: u64,
}

impl LogIndex {
    pub fn db(&self) -> Option<&Arc<Database>> {
        self.db.as_ref()
    }

    pub fn has_cached(&self, id: &ObjectId) -> bool {
        self.memory.contains_key(id) || self.nodes.contains_key(id)
    }

    /// Populates `self.nodes` in post-order so a node is inserted only after all of
    /// its ancestors are in `self.nodes` (preserving completeness across cancellations).
    pub fn ensure_nodes(
        &mut self,
        repo: &gix::Repository,
        tips: &[ObjectId],
        shallow: &HashSet<ObjectId>,
        cancel: &ide_core::CancellationToken,
    ) -> IdeResult<()> {
        if &self.shallow != shallow {
            self.nodes.clear();
            self.shallow = shallow.clone();
        }
        if tips.iter().all(|id| self.nodes.contains_key(id)) {
            return Ok(());
        }
        let cg = repo.commit_graph_if_enabled().ok().flatten();
        let db = self.db.clone();
        let txn = db.as_ref().and_then(|db| db.begin_read().ok());
        let table = txn.as_ref().and_then(|t| t.open_table(COMMITS).ok());
        let mut stack: Vec<(ObjectId, Option<NodeEntry>)> =
            tips.iter().copied().filter(|id| !self.nodes.contains_key(id)).map(|id| (id, None)).collect();
        let mut visiting: HashSet<ObjectId> = HashSet::new();
        while let Some((id, state)) = stack.pop() {
            if cancel.is_cancelled() {
                return Err(ide_core::IdeError::cancelled());
            }
            if let Some(entry) = state {
                visiting.remove(&id);
                self.nodes.insert(id, entry);
                continue;
            }
            if self.nodes.contains_key(&id) || !visiting.insert(id) {
                continue;
            }
            let (parents, time) = if let Some(cg_commit) = cg.as_ref().and_then(|g| g.commit_by_id(id)) {
                let parents = if shallow.contains(&id) {
                    Vec::new()
                } else {
                    let g = cg.as_ref().unwrap();
                    cg_commit
                        .iter_parents()
                        .map(|p| p.map(|pos| g.id_at(pos).to_owned()).map_err(gx))
                        .collect::<IdeResult<Vec<_>>>()?
                };
                (parents, cg_commit.committer_timestamp() as i64)
            } else {
                let record = self.get_with_table(repo, id, table.as_ref())?;
                let parents = if shallow.contains(&id) {
                    Vec::new()
                } else {
                    record
                        .parents
                        .iter()
                        .map(|s| ObjectId::from_hex(s.as_bytes()).map_err(gx))
                        .collect::<IdeResult<Vec<_>>>()?
                };
                (parents, (record.commit_time_ms / 1000.0) as i64)
            };
            stack.push((id, Some((parents.clone(), time))));
            for parent in parents.into_iter().rev() {
                if !self.nodes.contains_key(&parent) && !visiting.contains(&parent) {
                    stack.push((parent, None));
                }
            }
        }
        drop(table);
        drop(txn);
        if self.dirty.len() >= MAX_DIRTY_BATCH {
            self.flush();
        }
        Ok(())
    }

    /// A permanent DAG: refresh discovers only new objects, then joins arbitrary
    /// changed tips against known ancestry. Reachability is recomputed for resets/deleted refs.
    pub fn graph(
        &mut self,
        repo: &gix::Repository,
        tips: &[ObjectId],
        shallow: &HashSet<ObjectId>,
        first_parent: bool,
        cancel: &ide_core::CancellationToken,
    ) -> IdeResult<Vec<ObjectId>> {
        self.ensure_nodes(repo, tips, shallow, cancel)?;
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        let mut pending = tips.to_vec();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            ids.push(id);
            if let Some((parents, _)) = self.nodes.get(&id) {
                pending.extend(parents.iter().take(if first_parent { 1 } else { usize::MAX }).rev().copied());
            }
        }
        Ok(ids)
    }

    /// Non-symbolic local and remote branches whose tip can reach each commit in `commits`.
    pub fn containing_branches_batch(
        &mut self,
        repo: &gix::Repository,
        commits: &[ObjectId],
        shallow: &HashSet<ObjectId>,
        cancel: &ide_core::CancellationToken,
    ) -> IdeResult<Vec<Vec<String>>> {
        self.branches_reaching_batch(repo, commits, shallow, cancel, false, false)
    }

    /// The branches whose own first-parent line reaches each commit: the spine a branch stands
    /// for, without the side branches merged into it. This is what colours the graph, so a small
    /// branch that was merged into `main` keeps its own colour instead of taking `main`'s.
    pub fn mainline_branches_batch(
        &mut self,
        repo: &gix::Repository,
        commits: &[ObjectId],
        shallow: &HashSet<ObjectId>,
        cancel: &ide_core::CancellationToken,
    ) -> IdeResult<Vec<Vec<String>>> {
        // A remote's symbolic `HEAD` names the branch it points at and is what the graph colours
        // that stretch by, so it is kept here; the details panel lists branches only.
        self.branches_reaching_batch(repo, commits, shallow, cancel, true, true)
    }

    fn branches_reaching_batch(
        &mut self,
        repo: &gix::Repository,
        commits: &[ObjectId],
        shallow: &HashSet<ObjectId>,
        cancel: &ide_core::CancellationToken,
        first_parent: bool,
        symbolic: bool,
    ) -> IdeResult<Vec<Vec<String>>> {
        if commits.is_empty() {
            return Ok(Vec::new());
        }
        let mut branch_tips: Vec<(String, ObjectId)> = Vec::new();
        let mut unique_tips: Vec<ObjectId> = Vec::new();
        let platform = repo.references().map_err(gx)?;
        for reference in platform.all().map_err(gx)? {
            let Ok(mut reference) = reference else { continue };
            if !symbolic && reference.target().try_name().is_some() {
                continue;
            }
            let full = reference.name().as_bstr().to_owned();
            let Some(short) = full.strip_prefix(b"refs/heads/").or_else(|| full.strip_prefix(b"refs/remotes/")) else {
                continue;
            };
            let label = to_string(short.as_bstr());
            let Ok(id) = reference.peel_to_id().map(|id| id.detach()) else { continue };
            if !self.nodes.contains_key(&id) && repo.find_commit(id).is_err() {
                continue;
            }
            if !unique_tips.contains(&id) {
                unique_tips.push(id);
            }
            branch_tips.push((label, id));
        }
        self.ensure_nodes(repo, &unique_tips, shallow, cancel)?;
        let mut out = Vec::with_capacity(commits.len());
        for chunk in commits.chunks(64) {
            let mut reaches: HashMap<ObjectId, u64> = HashMap::new();
            let mut stack: Vec<(ObjectId, bool)> = Vec::new();
            for &tip in &unique_tips {
                if reaches.contains_key(&tip) {
                    continue;
                }
                stack.push((tip, false));
                while let Some((node, expanded)) = stack.pop() {
                    if cancel.is_cancelled() {
                        return Err(ide_core::IdeError::cancelled());
                    }
                    if reaches.contains_key(&node) {
                        continue;
                    }
                    if !expanded {
                        stack.push((node, true));
                        if let Some((parents, _)) = self.nodes.get(&node) {
                            let walked = if first_parent { &parents[..parents.len().min(1)] } else { &parents[..] };
                            for &p in walked.iter().rev() {
                                if !reaches.contains_key(&p) {
                                    stack.push((p, false));
                                }
                            }
                        }
                    } else {
                        let mut mask = 0u64;
                        for (bit, &target) in chunk.iter().enumerate() {
                            if node == target {
                                mask |= 1u64 << bit;
                            }
                        }
                        if let Some((parents, _)) = self.nodes.get(&node) {
                            let walked = if first_parent { &parents[..parents.len().min(1)] } else { &parents[..] };
                            for &p in walked {
                                mask |= reaches.get(&p).copied().unwrap_or(0);
                            }
                        }
                        reaches.insert(node, mask);
                    }
                }
            }
            for (bit, &target) in chunk.iter().enumerate() {
                if !self.nodes.contains_key(&target) {
                    out.push(Vec::new());
                    continue;
                }
                let flag = 1u64 << bit;
                let mut names: Vec<String> = branch_tips
                    .iter()
                    .filter(|(_, tip)| (reaches.get(tip).copied().unwrap_or(0) & flag) != 0)
                    .map(|(name, _)| name.clone())
                    .collect();
                names.sort();
                names.dedup();
                out.push(names);
            }
        }
        Ok(out)
    }

    pub fn open(&mut self, dir: &Path) {
        if self.opened {
            return;
        }
        self.opened = true;
        // Several windows can read the same worktree; redb permits one owning
        // handle per file, shared here rather than silently disabling its index.
        static DATABASES: OnceLock<Mutex<HashMap<std::path::PathBuf, Weak<Database>>>> = OnceLock::new();
        let path = dir.join("commits.redb");
        let mut databases = DATABASES.get_or_init(Mutex::default).lock().unwrap_or_else(|p| p.into_inner());
        self.db = databases.get(&path).and_then(Weak::upgrade).or_else(|| {
            let db = Arc::new(
                std::fs::create_dir_all(dir)
                    .ok()
                    .and_then(|_| Database::builder().set_cache_size(DB_CACHE_BYTES).create(&path).ok())?,
            );
            drop_stale_tables(&db);
            databases.insert(path, Arc::downgrade(&db));
            Some(db)
        });
    }

    pub fn get(&mut self, repo: &gix::Repository, id: ObjectId) -> IdeResult<Arc<Commit>> {
        self.get_with_table(repo, id, None)
    }

    /// Reloads the mailmap when one of [`crate::Repo::mailmap_files`] changed since
    /// the last read, so a Log refresh applies an edit with no restart. Called once per top-level
    /// operation, not per commit.
    pub(crate) fn mailmap(&mut self, repo: &gix::Repository, r: &crate::Repo) {
        let dirty = r.mailmap_dirty.swap(false, std::sync::atomic::Ordering::Acquire);
        let files = r.mailmap_files();
        let stamp: Vec<_> = files.iter().cloned().zip(crate::repo::stamp(&files)).collect();
        if dirty || stamp != self.mailmap_stamp {
            // gix opens relative mailmap.file paths from the process directory. Point its
            // in-memory snapshot at the same worktree-relative file we watch.
            let mut repo = repo.clone();
            if let Ok(Some(path)) = repo.config_snapshot().trusted_path("mailmap.file")
                && path.is_relative()
                && let Some(file) = files.get(1)
                && let Ok(path) = gix::path::into_bstr(file.as_path())
            {
                let _ = repo.config_snapshot_mut().set_value(&gix::config::tree::Mailmap::FILE, path.as_ref());
            }
            self.mailmap = repo.open_mailmap();
            self.mailmap_stamp = stamp;
            self.mailmap_generation += 1;
        }
    }

    /// The commit with the author mapped through `.mailmap`, as `git log --format=%aN` shows it.
    /// Caches keep the raw values: the mapping is applied on read, so it never goes stale.
    fn mailmapped(&self, commit: Arc<Commit>) -> Arc<Commit> {
        if let Some(mapped) = self.mailmap.try_resolve(gix::actor::SignatureRef {
            name: commit.author.as_bytes().as_bstr(),
            email: commit.email.as_bytes().as_bstr(),
            time: "",
        }) {
            let mut out = (*commit).clone();
            out.author = to_string(mapped.name.as_bstr());
            out.email = to_string(mapped.email.as_bstr());
            return Arc::new(out);
        }
        commit
    }

    pub fn get_with_table(
        &mut self,
        repo: &gix::Repository,
        id: ObjectId,
        open_table: Option<&ReadOnlyTable<&str, &[u8]>>,
    ) -> IdeResult<Arc<Commit>> {
        if let Some(commit) = self.memory.get(&id) {
            return Ok(self.mailmapped(commit.clone()));
        }
        let key = id.to_string();
        let cached = if let Some(table) = open_table {
            table
                .get(key.as_str())
                .ok()
                .flatten()
                .and_then(|v| serde_json::from_slice::<Commit>(v.value()).ok())
                .filter(|c| c.id == key)
        } else {
            self.db.as_ref().and_then(|db| {
                let txn = db.begin_read().ok()?;
                let table = txn.open_table(COMMITS).ok()?;
                let value = table.get(key.as_str()).ok()??;
                serde_json::from_slice::<Commit>(value.value()).ok().filter(|c| c.id == key)
            })
        };
        let commit = if let Some(commit) = cached {
            Arc::new(commit)
        } else {
            let commit = repo.find_commit(id).map_err(gx)?;
            let author = commit.author().map_err(gx)?;
            let committer = commit.committer().map_err(gx)?;
            let encoding = commit_encoding(&commit);
            let text = |bytes: &[u8]| commit_text(bytes.trim().as_bstr(), encoding);
            let message = text(commit.message_raw_sloppy());
            let summary_text = subject(message.as_bytes().as_bstr());
            let message_truncated = message != summary_text;
            let record = Arc::new(Commit {
                id: key.clone(),
                short_id: key[..key.len().min(8)].to_string(),
                parents: commit.parent_ids().map(|p| p.to_string()).collect(),
                graph_parents: None,
                graph_dashed: Vec::new(),
                dashed: Vec::new(),
                on_current_branch: None,
                containing_branches: Vec::new(),
                author: text(author.name),
                email: text(author.email),
                committer: text(committer.name),
                committer_email: text(committer.email),
                time_ms: author.time().map(|t| t.seconds as f64 * 1000.0).unwrap_or(0.0),
                commit_time_ms: committer.time().map(|t| t.seconds as f64 * 1000.0).unwrap_or(0.0),
                summary: summary_text.clone(),
                message: summary_text,
                message_truncated,
                history_path: None,
                log_position: None,
                log_total: None,
                log_merge_time_ms: None,
                graph_boundary_parents: Vec::new(),
                refs: Vec::new(),
            });
            if self.db.is_some() {
                self.dirty.push(record.clone());
                if open_table.is_none() && self.dirty.len() >= MAX_DIRTY_BATCH {
                    self.flush();
                }
            }
            record
        };
        // Keep hot pages in memory; older metadata stays in the persistent index.
        if self.memory.len() >= MAX_MEMORY_COMMITS {
            self.memory.clear();
        }
        self.memory.insert(id, commit.clone());
        Ok(self.mailmapped(commit))
    }

    pub fn message(&mut self, repo: &gix::Repository, id: ObjectId) -> IdeResult<String> {
        if let Some(message) = self.messages.get(&id) {
            return Ok(message.clone());
        }
        let key = id.to_string();
        let cached = self.db.as_ref().and_then(|db| {
            let txn = db.begin_read().ok()?;
            let table = txn.open_table(MESSAGES).ok()?;
            Some(table.get(key.as_str()).ok()??.value().to_string())
        });
        let message = if let Some(message) = cached {
            message
        } else {
            let commit = repo.find_commit(id).map_err(gx)?;
            let message = commit_text(commit.message_raw_sloppy(), commit_encoding(&commit)).trim_end().to_string();
            if self.db.is_some() {
                self.dirty_messages.push((key, message.clone()));
            }
            message
        };
        if self.messages.len() >= MAX_MEMORY_MESSAGES {
            self.messages.clear();
        }
        self.messages.insert(id, message.clone());
        Ok(message)
    }

    pub fn flush(&mut self) {
        if !self.dirty.is_empty() || !self.dirty_messages.is_empty() {
            let result = (|| -> Result<(), Box<dyn std::error::Error>> {
                let Some(db) = &self.db else {
                    return Ok(());
                };
                let txn = db.begin_write()?;
                {
                    let mut table = txn.open_table(COMMITS)?;
                    for commit in &self.dirty {
                        let bytes = serde_json::to_vec(commit.as_ref())?;
                        table.insert(commit.id.as_str(), bytes.as_slice())?;
                    }
                }
                {
                    let mut table = txn.open_table(MESSAGES)?;
                    for (id, message) in &self.dirty_messages {
                        table.insert(id.as_str(), message.as_str())?;
                    }
                }
                txn.commit()?;
                Ok(())
            })();
            if let Err(error) = result {
                tracing::warn!("Git log cache write failed: {error}");
            }
            self.dirty_messages.clear();
            self.dirty.clear();
        }
        if self.memory.len() > MAX_MEMORY_COMMITS {
            self.memory.clear();
        }
    }
}

pub(crate) fn normalize_user(user: &str) -> String {
    user.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

pub(crate) fn matches_user(query: &str, name: &str, email: &str) -> bool {
    let query_name = query.split('<').next().unwrap_or(query).trim();
    let query_email = query.split('<').nth(1).map(|s| s.trim_end_matches('>')).unwrap_or(query);
    let target =
        [normalize_user(name), normalize_user(email), normalize_user(email.split('@').next().unwrap_or(email))];
    [query_name, query_email, query_email.split('@').next().unwrap_or(query_email)]
        .iter()
        .any(|alias| target.contains(&normalize_user(alias)))
}

/// git's subject (`%s`, `git log --oneline`): the message's first paragraph on one line.
/// A whitespace-only line ends the paragraph, as in git; `\r\n` endings count as newlines.
pub(crate) fn subject(message: &gix::bstr::BStr) -> String {
    let lines = message.lines().map(|l| l.trim_end()).skip_while(|l| l.is_empty());
    let paragraph: Vec<String> = lines.take_while(|l| !l.is_empty()).map(|l| to_string(l.as_bstr())).collect();
    // git skips leading whitespace (blank lines and the first line's indent) before the subject.
    paragraph.join(" ").trim_start().to_owned()
}

/// Drops tables an older version wrote, so outdated summaries don't stay on disk.
fn drop_stale_tables(db: &Database) {
    let Ok(txn) = db.begin_write() else { return };
    let mut dropped = false;
    for table in STALE_COMMITS {
        dropped |= txn.delete_table(table).unwrap_or(false);
    }
    dropped |= txn.delete_table(STALE_MESSAGES).unwrap_or(false);
    if dropped {
        let _ = txn.commit();
    }
}

