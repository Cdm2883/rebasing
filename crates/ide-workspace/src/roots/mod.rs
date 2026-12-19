//! Source / test / resource / excluded roots ("content roots" in IDEA terms).
//!
//! Roots are auto-detected from build files ([`detect`]) and merged with the
//! user's Project Structure marks ([`ProjectRoots::compute`]): a user mark on a
//! folder always wins, and `unmarked` hides a detected root. Paths are
//! project-relative and `/`-separated; `""` is the project root itself.

mod detect;
pub mod eclipse;
pub(crate) use detect::{BUILD_FILES, virtual_env_marker};
mod gradle;
mod java;
mod maven;

pub use detect::{PYTHON_FILES, affects_roots, detect};
pub use java::unmanaged_java_source_paths;

use ide_core::settings::ProjectStructureSettings;
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum RootKind {
    Source,
    Test,
    Resources,
    TestResources,
    Excluded,
}

impl RootKind {
    /// Test sources and test resources.
    pub fn is_test(self) -> bool {
        matches!(self, Self::Test | Self::TestResources)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SourceFolder {
    /// Project-relative, `/`-separated; `""` = the project root.
    pub path: String,
    pub kind: RootKind,
    /// Build file the root was detected from (`"pom.xml"`, `"app/build.gradle.kts"`);
    /// `None` for a folder the user marked.
    pub detected_from: Option<String>,
}

impl SourceFolder {
    /// Whether this root is an auto-detected excluded linked Git worktree.
    pub fn is_detected_worktree(&self) -> bool {
        self.kind == RootKind::Excluded
            && self.detected_from.as_deref().is_some_and(|from| from == ".git" || from.ends_with("/.git"))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRoots {
    /// Effective roots, sorted by path.
    pub roots: Vec<SourceFolder>,
    /// Every auto-detected root, including ones the user overrode or unmarked.
    pub detected: Vec<SourceFolder>,
}

/// `/`-separated, no leading `./` or `/`, no trailing `/` (mirrors the UI's `normalizeFolder`).
pub fn normalize(path: &str) -> String {
    let mut p = path.trim().replace('\\', "/");
    while let Some(rest) = p.strip_prefix("./") {
        p = rest.to_owned();
    }
    let p = p.trim_matches('/');
    if p == "." { String::new() } else { p.to_owned() }
}

fn is_inside(rel: &str, root: &str) -> bool {
    root.is_empty() || rel == root || (rel.starts_with(root) && rel.as_bytes().get(root.len()) == Some(&b'/'))
}

impl ProjectRoots {
    /// Merges detected roots with the user's marks.
    pub fn compute(detected: Vec<SourceFolder>, ps: &ProjectStructureSettings) -> Self {
        let mut roots: Vec<SourceFolder> = Vec::new();
        let mut user = |list: &[String], kind: RootKind| {
            for p in list.iter().map(|p| normalize(p)) {
                if !roots.iter().any(|r| r.path == p) {
                    roots.push(SourceFolder { path: p, kind, detected_from: None });
                }
            }
        };
        user(&ps.source_roots, RootKind::Source);
        user(&ps.test_roots, RootKind::Test);
        user(&ps.resource_roots, RootKind::Resources);
        user(&ps.test_resource_roots, RootKind::TestResources);
        user(&ps.excluded, RootKind::Excluded);
        let unmarked: Vec<String> = ps.unmarked.iter().map(|p| normalize(p)).collect();
        for d in &detected {
            if !unmarked.contains(&d.path) && !roots.iter().any(|r| r.path == d.path) {
                roots.push(d.clone());
            }
        }
        roots.sort_by(|a, b| a.path.cmp(&b.path));
        Self { roots, detected }
    }

    /// The innermost root containing `rel` (a project-relative path).
    pub fn root_for(&self, rel: &str) -> Option<&SourceFolder> {
        self.roots.iter().filter(|r| is_inside(rel, &r.path)).max_by_key(|r| r.path.len())
    }

    /// IDEA's "Project Test Files": under a test (resource) root, or a test file by name
    /// (`*_test.go`, `*.test.ts`, `*.spec.js`, `test_*.py`) — like IDEA's `TestSourcesFilter`s.
    pub fn is_test(&self, rel: &str) -> bool {
        match self.root_for(rel) {
            Some(r) if r.kind.is_test() => true,
            Some(r) if r.kind == RootKind::Excluded => false,
            _ => is_test_file_name(rel.rsplit('/').next().unwrap_or(rel)),
        }
    }

    /// Effective resource folders (project-relative): served at `/` for web file references.
    pub fn resource_dirs(&self) -> Vec<&str> {
        self.roots.iter().filter(|r| r.kind == RootKind::Resources).map(|r| r.path.as_str()).collect()
    }

    /// Effective excluded folders as anchored globs (`/target`), for the index, watcher and search.
    pub fn excluded_globs(&self) -> Vec<String> {
        self.roots
            .iter()
            .filter(|r| r.kind == RootKind::Excluded && !r.path.is_empty())
            .map(|r| format!("/{}", r.path))
            .collect()
    }
}

/// Test files recognised by name, whatever their folder.
pub fn is_test_file_name(name: &str) -> bool {
    if name.ends_with("_test.go") {
        return true;
    }
    if let Some(stem) = name.strip_suffix(".py") {
        return stem.starts_with("test_") || stem.ends_with("_test") || stem == "conftest";
    }
    // `x.test.ts`, `x.spec.jsx`, `x.test.mjs`, …
    let mut parts = name.rsplitn(3, '.');
    let ext = parts.next().unwrap_or("");
    let kind = parts.next().unwrap_or("");
    parts.next().is_some()
        && matches!(kind, "test" | "spec")
        && matches!(ext, "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts")
}

