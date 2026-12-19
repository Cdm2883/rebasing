//! Window grouping is independent of a window's project or workspace.
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Selects every open project window eligible to merge with `caller`.
/// `is_project` returns `true` for open local or remote project windows and `false` for
/// non-project windows (welcome screen, LightEdit).
pub fn merge_candidates(windows: &[String], caller: &str, is_project: impl Fn(&str) -> bool) -> Vec<String> {
    if !is_project(caller) {
        return Vec::new();
    }
    windows.iter().filter(|label| is_project(label)).cloned().collect()
}

/// Chooses the existing project window a new (or ungrouped) project window should join as a tab
/// when `general.openProjectIn == "tab"`: prefers `preferred`, else the first eligible
/// project window in `windows`, skipping `exclude` (when joining an already-existing window).
pub fn merge_anchor(
    windows: &[String],
    preferred: Option<&str>,
    exclude: Option<&str>,
    is_project: impl Fn(&str) -> bool,
) -> Option<String> {
    let eligible = |label: &str| exclude != Some(label) && is_project(label);
    if let Some(label) = preferred.filter(|label| eligible(label)) {
        return Some(label.to_owned());
    }
    windows.iter().find(|label| eligible(label)).cloned()
}

/// Restored groups to create from reopened window labels (`(members, selected)` per saved entry).
/// When `merge_all` is true (`general.openProjectIn == "tab"`), every restored project window
/// (and `caller`, when it opened a project outside the saved session) is combined into one group.
pub fn plan_restore(restored: &[(Vec<String>, Option<String>)], caller: &str, merge_all: bool) -> Vec<WindowGroup> {
    if !merge_all {
        return restored
            .iter()
            .filter(|(labels, _)| labels.len() > 1)
            .map(|(labels, selected)| {
                let selected =
                    selected.as_ref().filter(|s| labels.contains(s)).cloned().unwrap_or_else(|| labels[0].clone());
                WindowGroup { members: labels.clone(), selected }
            })
            .collect();
    }
    let mut members = Vec::new();
    let mut selected = None;
    for (labels, group_selected) in restored {
        if selected.is_none() && labels.iter().any(|l| l == caller) {
            selected = group_selected.as_ref().filter(|s| labels.contains(s)).cloned();
        }
        for label in labels {
            if !members.contains(label) {
                members.push(label.clone());
            }
        }
    }
    if !members.is_empty() && !members.iter().any(|l| l == caller) {
        members.insert(0, caller.to_owned());
        selected = Some(caller.to_owned());
    }
    if members.len() < 2 {
        return Vec::new();
    }
    let selected = selected
        .filter(|s| members.contains(s))
        .unwrap_or_else(|| if members.iter().any(|l| l == caller) { caller.to_owned() } else { members[0].clone() });
    vec![WindowGroup { members, selected }]
}

/// Platform adapters supply the system's tab preference and active project state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabbingPreference {
    Always,
    InFullScreen,
    Manually,
}

pub fn should_group_new_project(
    preference: TabbingPreference,
    fullscreen: bool,
    active_project: bool,
    light_edit: bool,
) -> bool {
    active_project
        && !light_edit
        && match preference {
            TabbingPreference::Always => true,
            TabbingPreference::InFullScreen => fullscreen,
            TabbingPreference::Manually => false,
        }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowGroup {
    pub members: Vec<String>,
    pub selected: String,
}

#[derive(Debug, Default)]
pub struct WindowGroups {
    groups: Vec<WindowGroup>,
}

impl WindowGroups {
    pub fn group(&self, member: &str) -> Option<&WindowGroup> {
        self.groups.iter().find(|g| g.members.iter().any(|m| m == member))
    }

    pub fn in_same_group(&self, a: &str, b: &str) -> bool {
        self.group(a).is_some_and(|g| g.members.iter().any(|m| m == b))
    }

    pub fn groups(&self) -> &[WindowGroup] {
        &self.groups
    }

    pub fn merge(&mut self, members: Vec<String>, selected: &str) -> IdeResult<()> {
        let mut unique = Vec::new();
        for member in members {
            if !unique.contains(&member) {
                unique.push(member);
            }
        }
        if unique.len() < 2 || !unique.iter().any(|m| m == selected) {
            return Err(IdeError::invalid("Open at least two project windows to create a window group"));
        }
        for member in &unique {
            self.detach(member);
        }
        self.groups.push(WindowGroup { members: unique, selected: selected.to_owned() });
        Ok(())
    }

    /// Adds a window to the anchor's group without merging unrelated groups.
    pub fn join(&mut self, anchor: &str, member: &str) -> IdeResult<()> {
        let mut members = self.group(anchor).map(|g| g.members.clone()).unwrap_or_else(|| vec![anchor.to_owned()]);
        members.push(member.to_owned());
        self.merge(members, anchor)
    }

    pub fn select(&mut self, caller: &str, target: &str) -> IdeResult<WindowGroup> {
        let group = self
            .groups
            .iter_mut()
            .find(|g| g.members.iter().any(|m| m == caller))
            .ok_or_else(|| IdeError::not_found("This window is not grouped"))?;
        if !group.members.iter().any(|m| m == target) {
            return Err(IdeError::invalid("The window is not in this group"));
        }
        let before = group.clone();
        group.selected = target.to_owned();
        Ok(before)
    }

    /// The system showed `member`'s tab itself (the macOS Window menu): it becomes the selection.
    /// Whether the selection changed.
    pub fn shown(&mut self, member: &str) -> bool {
        let Some(group) = self.groups.iter_mut().find(|g| g.members.iter().any(|m| m == member)) else {
            return false;
        };
        if group.selected == member {
            return false;
        }
        group.selected = member.to_owned();
        true
    }

    /// The member `detach(member)` will make active: the selection, or the selected member's neighbour.
    pub fn successor(&self, member: &str) -> Option<String> {
        let group = self.group(member)?;
        if group.selected != member {
            return Some(group.selected.clone());
        }
        let index = group.members.iter().position(|m| m == member)?;
        let next = if index + 1 < group.members.len() { index + 1 } else { index.checked_sub(1)? };
        Some(group.members[next].clone())
    }

    /// Returns the remaining active member, including when the last pair dissolves.
    pub fn detach(&mut self, member: &str) -> Option<String> {
        let selected = self.successor(member)?;
        let i = self.groups.iter().position(|g| g.members.iter().any(|m| m == member))?;
        let group = &mut self.groups[i];
        group.members.retain(|m| m != member);
        group.selected = selected.clone();
        if group.members.len() < 2 {
            self.groups.remove(i);
        }
        Some(selected)
    }

    pub fn reorder(&mut self, caller: &str, members: Vec<String>) -> IdeResult<()> {
        let group = self
            .groups
            .iter_mut()
            .find(|g| g.members.iter().any(|m| m == caller))
            .ok_or_else(|| IdeError::not_found("This window is not grouped"))?;
        let mut expected = group.members.clone();
        let mut actual = members.clone();
        expected.sort();
        actual.sort();
        if expected != actual {
            return Err(IdeError::invalid("Reordering must preserve every window exactly once"));
        }
        group.members = members;
        Ok(())
    }

    /// Replaces `old` with `new` in place while preserving tab order and selection.
    pub fn replace_member(&mut self, old: &str, new: &str) -> bool {
        let Some(group) = self.groups.iter_mut().find(|g| g.members.iter().any(|m| m == old)) else {
            return false;
        };
        if old != new && group.members.iter().any(|m| m == new) {
            return false;
        }
        for member in &mut group.members {
            if member == old {
                *member = new.to_owned();
            }
        }
        if group.selected == old {
            group.selected = new.to_owned();
        }
        true
    }
}

/// One entry of the window session reopened at the next start (`window-groups.json`): a
/// window group, or a single project window (one project).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedWindows {
    pub projects: Vec<PathBuf>,
    /// Index into `projects` of the group's selected tab.
    pub selected: usize,
}

/// The project windows open now, to reopen at the next start: every group with its selected
/// tab, then each window outside a group, in the order of `windows`. `project_of` gives a
/// window's project (`None` for the welcome screen or LightEdit). `None` while a grouped
/// window has no project yet (a restored member still opening): keep the previous session.
pub fn session(
    groups: &[WindowGroup],
    windows: &[String],
    project_of: impl Fn(&str) -> Option<PathBuf>,
) -> Option<Vec<SavedWindows>> {
    let mut saved = Vec::new();
    for group in groups {
        let projects: Option<Vec<PathBuf>> = group.members.iter().map(|label| project_of(label)).collect();
        let selected = group.members.iter().position(|l| l == &group.selected).unwrap_or(0);
        saved.push(SavedWindows { projects: projects?, selected });
    }
    for label in windows {
        if groups.iter().any(|g| g.members.contains(label)) {
            continue;
        }
        if let Some(project) = project_of(label)
            && !saved.iter().any(|s| s.projects.contains(&project))
        {
            saved.push(SavedWindows { projects: vec![project], selected: 0 });
        }
    }
    Some(saved)
}

