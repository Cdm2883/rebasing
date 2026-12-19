//! Change lists (IDE-side grouping of local changes), persisted per project in
//! `.openidea/changelists.json` like IDEA's `workspace.xml`. Which list a file belongs
//! to is decided by the UI; this module only loads and saves the state.

use crate::{Changelist, ChangelistState};
use ide_core::IdeResult;
use std::path::Path;

pub const DEFAULT_ID: &str = "default";
pub const DEFAULT_NAME: &str = "Changes";

impl ChangelistState {
    /// The default "Changes" list, active, with no file assignments.
    pub fn initial() -> Self {
        ChangelistState {
            lists: vec![Changelist {
                id: DEFAULT_ID.into(),
                name: DEFAULT_NAME.into(),
                comment: String::new(),
                applied_commit: None,
            }],
            active: DEFAULT_ID.into(),
            files: Default::default(),
        }
    }

    /// Repairs hand-edited or stale state: at least one list, a valid active list,
    /// unique ids, assignments only to existing lists.
    fn normalized(mut self) -> Self {
        let mut seen = std::collections::HashSet::new();
        self.lists.retain(|l| !l.id.is_empty() && seen.insert(l.id.clone()));
        if self.lists.is_empty() {
            return ChangelistState { files: Default::default(), ..Self::initial() };
        }
        if !self.lists.iter().any(|l| l.id == self.active) {
            self.active = self.lists[0].id.clone();
        }
        let ids: std::collections::HashSet<String> = self.lists.iter().map(|l| l.id.clone()).collect();
        self.files.retain(|_, id| ids.contains(id));
        self
    }
}

pub fn load(file: &Path) -> ChangelistState {
    std::fs::read(file)
        .ok()
        .and_then(|b| decode(&b).ok())
        .map(ChangelistState::normalized)
        .unwrap_or_else(ChangelistState::initial)
}

fn decode(bytes: &[u8]) -> serde_json::Result<ChangelistState> {
    let mut value: serde_json::Value = serde_json::from_slice(bytes)?;
    if let Some(lists) = value.get_mut("lists").and_then(serde_json::Value::as_array_mut) {
        for list in lists.iter_mut().filter_map(serde_json::Value::as_object_mut) {
            if let Some(source) = list.remove("cherryPick") {
                list.entry("appliedCommit").or_insert(source);
            }
        }
    }
    serde_json::from_value(value)
}

pub fn save(file: &Path, state: &ChangelistState) -> IdeResult<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let state = state.clone().normalized();
    let json = serde_json::to_vec_pretty(&state).map_err(|e| ide_core::IdeError::internal(e.to_string()))?;
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, file)?;
    Ok(())
}

/// Adds `entries` (e.g. `/shelf/`) to `<dir>/.gitignore` unless already listed, so
/// per-user state in the project folder stays out of version control (IDEA writes
/// `.idea/.gitignore` the same way).
pub fn ensure_ignored(dir: &Path, entries: &[&str]) -> IdeResult<()> {
    let file = dir.join(".gitignore");
    let current = std::fs::read_to_string(&file).unwrap_or_default();
    let missing: Vec<&str> = entries.iter().copied().filter(|e| !current.lines().any(|l| l.trim() == *e)).collect();
    if missing.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let mut text = current;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    if text.is_empty() {
        text.push_str("# Per-user IDE state\n");
    }
    for e in missing {
        text.push_str(e);
        text.push('\n');
    }
    std::fs::write(file, text)?;
    Ok(())
}

