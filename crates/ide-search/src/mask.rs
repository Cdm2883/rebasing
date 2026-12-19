//! IDEA-style file masks (`*.kt, *.java, !*Test.kt`).

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ide_core::{IdeError, IdeResult};
use std::path::{Component, Path};

impl crate::SearchScope {
    /// Only a directory scope can lift its containing project marks, never user-supplied masks.
    pub fn project_path_masks(&self, root: &Path, folders: &[String]) -> Vec<String> {
        let mut paths: Vec<_> = folders.iter().map(|d| Path::new(d.trim_start_matches('/'))).collect();
        let selected = match self {
            Self::Directory { path } => Some(root.join(path)),
            _ => None,
        };
        let mut aliases = Vec::new();
        if let Some(selected) = selected.as_ref().and_then(|p| p.strip_prefix(root).ok())
            && paths.iter().any(|mark| selected.starts_with(mark))
            && let Some(target) = directory_target(root, selected)
        {
            paths.retain(|mark| !selected.starts_with(mark));
            // A selected link is walked under its own name. Independent marks at its target
            // still apply to the same files through that name.
            if target != selected {
                for mark in &paths {
                    if target.starts_with(mark) {
                        aliases.push(selected.to_owned());
                    } else if let Ok(rest) = mark.strip_prefix(&target) {
                        aliases.push(selected.join(rest));
                    }
                }
            }
        }
        paths
            .into_iter()
            .chain(aliases.iter().map(|p| p.as_path()))
            .flat_map(|d| {
                let d = d.to_string_lossy().replace('\\', "/");
                [format!("{d}/**"), format!("/{d}")]
            })
            .collect()
    }
}

/// The walker follows an explicitly supplied root even though it skips links below it.
fn directory_target(root: &Path, selected: &Path) -> Option<std::path::PathBuf> {
    let safe =
        |p: &Path| p.components().all(|c| matches!(c, Component::Normal(name) if !name.eq_ignore_ascii_case(".git")));
    if !safe(selected) {
        return None;
    }
    let real_root = root.canonicalize().ok()?;
    let real = root.join(selected).canonicalize().ok()?;
    if let Ok(target) = real.strip_prefix(real_root) {
        return safe(target).then(|| target.to_owned());
    }
    if real.components().any(|c| c.as_os_str().eq_ignore_ascii_case(".git")) {
        return None;
    }
    // The first link, not the nearest exclusion, bounds the external tree. A directory
    // below it may be marked independently, but a second link must not escape that tree.
    let mut link = root.to_owned();
    for part in selected {
        link.push(part);
        if link.is_symlink() {
            let relative = real.strip_prefix(link.canonicalize().ok()?).ok()?;
            return Some(link.strip_prefix(root).ok()?.join(relative));
        }
    }
    None
}

/// Masks without a `/` match the file name; masks with one match the path
/// relative to the project root (`src/**/*.ts`).
#[derive(Debug)]
pub struct FileMask {
    include_name: GlobSet,
    include_path: GlobSet,
    exclude_name: GlobSet,
    exclude_path: GlobSet,
    has_include: bool,
    exclude_dirs: GlobSet,
}

impl FileMask {
    /// Every entry may hold several comma-separated masks; a leading `!`
    /// moves a mask to the opposite list.
    pub fn new(include: &[String], exclude: &[String]) -> IdeResult<Self> {
        let mut inc = Lists::default();
        let mut exc = Lists::default();
        let mut dirs = Lists::default();
        for (entries, is_include_list) in [(include, true), (exclude, false)] {
            for mask in entries.iter().flat_map(|e| e.split(',')) {
                let mask = mask.trim();
                let (negated, mask) = match mask.strip_prefix('!') {
                    Some(rest) => (true, rest.trim()),
                    None => (false, mask),
                };
                if mask.is_empty() {
                    continue;
                }
                let target = if is_include_list != negated { &mut inc } else { &mut exc };
                target.push(mask)?;
                // Only a trailing /** guarantees that every descendant is excluded.
                // File masks and inclusion masks cannot safely prune a directory.
                if is_include_list == negated
                    && !mask.contains('\\')
                    && let Some(prefix) = mask.strip_suffix("/**")
                    && !prefix.is_empty()
                {
                    dirs.push(&format!("{prefix}/"))?;
                }
            }
        }
        Ok(Self {
            has_include: inc.count > 0,
            exclude_dirs: dirs.path.build().map_err(glob_error)?,
            include_name: inc.name.build().map_err(glob_error)?,
            include_path: inc.path.build().map_err(glob_error)?,
            exclude_name: exc.name.build().map_err(glob_error)?,
            exclude_path: exc.path.build().map_err(glob_error)?,
        })
    }

    pub(crate) fn has_directory_exclusions(&self) -> bool {
        !self.exclude_dirs.is_empty()
    }

    /// Whether an exclusion covers every file below this directory. This is
    /// deliberately conservative; ordinary masks still filter individual files.
    pub fn excludes_dir(&self, rel_path: &str) -> bool {
        if self.exclude_dirs.is_empty() {
            return false;
        }
        let path = format!("{rel_path}/");
        path.match_indices('/').any(|(i, _)| self.exclude_dirs.is_match(&path[..=i]))
    }

    /// `rel_path` uses `/` separators.
    pub fn matches(&self, rel_path: &str) -> bool {
        let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
        if self.has_include && !self.include_name.is_match(name) && !self.include_path.is_match(rel_path) {
            return false;
        }
        !(self.exclude_name.is_match(name) || self.exclude_path.is_match(rel_path))
    }
}

struct Lists {
    name: GlobSetBuilder,
    path: GlobSetBuilder,
    count: usize,
}

impl Default for Lists {
    fn default() -> Self {
        Self { name: GlobSetBuilder::new(), path: GlobSetBuilder::new(), count: 0 }
    }
}

impl Lists {
    fn push(&mut self, mask: &str) -> IdeResult<()> {
        let mask = mask.trim_start_matches("./");
        let (set, mask) =
            if mask.contains('/') { (&mut self.path, mask.trim_start_matches('/')) } else { (&mut self.name, mask) };
        let glob = GlobBuilder::new(mask)
            .literal_separator(true)
            .backslash_escape(true)
            .case_insensitive(cfg!(any(target_os = "macos", target_os = "windows")))
            .build()
            .map_err(|e| IdeError::invalid(format!("Invalid file mask `{mask}`: {}", e.kind())))?;
        set.add(glob);
        self.count += 1;
        Ok(())
    }
}

fn glob_error(e: globset::Error) -> IdeError {
    IdeError::invalid(format!("Invalid file mask: {e}"))
}

