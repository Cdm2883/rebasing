//! Version managers that keep one install per tool version (mise, asdf): where their
//! installs and shims live. SDK detection lists the installs; child processes get the
//! shims on `PATH` when the manager's shell hook didn't run (an app started from the Dock,
//! `mise activate` only in an interactive rc file).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub const MISE: &str = "mise";
pub const ASDF: &str = "asdf";

/// A toolchain the version managers install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Java,
    Node,
    Python,
    Go,
    Maven,
    Gradle,
    Ruby,
    Zig,
}

impl Tool {
    /// The tool's names in mise and asdf plugins (`nodejs`, `golang` are asdf's).
    pub fn names(self) -> &'static [&'static str] {
        match self {
            Tool::Java => &["java"],
            Tool::Node => &["node", "nodejs"],
            Tool::Python => &["python"],
            Tool::Go => &["go", "golang"],
            Tool::Maven => &["maven"],
            Tool::Gradle => &["gradle"],
            Tool::Ruby => &["ruby"],
            Tool::Zig => &["zig"],
        }
    }
}

/// One version manager's data directory (`installs/`, `shims/`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manager {
    pub name: &'static str,
    pub dir: PathBuf,
}

impl Manager {
    pub fn shims(&self) -> PathBuf {
        self.dir.join("shims")
    }

    /// `installs/<tool>/<version>` directories of `tool`, sorted. The alias links mise
    /// adds next to an install (`21 -> ./21.0.2`, `latest`) are left out; a link to an
    /// install elsewhere (`mise link`) is kept.
    pub fn installs(&self, tool: Tool) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for name in tool.names() {
            let Ok(entries) = std::fs::read_dir(self.dir.join("installs").join(name)) else { continue };
            for e in entries.flatten() {
                let path = e.path();
                let alias = e.file_type().is_ok_and(|t| t.is_symlink())
                    && std::fs::read_link(&path).is_ok_and(|t| t.is_relative() && t.components().count() <= 2);
                if !alias && path.is_dir() {
                    out.push(path);
                }
            }
        }
        out.sort();
        out
    }

    /// The install of `tool` named `version` exactly (alias links included).
    pub fn install_named(&self, tool: Tool, version: &str) -> Option<PathBuf> {
        if version.is_empty() || version.contains(['/', '\\']) || version.starts_with('.') {
            return None;
        }
        tool.names().iter().map(|n| self.dir.join("installs").join(n).join(version)).find(|p| p.is_dir())
    }
}

/// mise's and asdf's data directories that exist, as this process's environment (and the
/// login shell's) set them.
pub fn managers() -> Vec<Manager> {
    let lookup = |k: &str| {
        crate::process::host_var_os(k)
            .or_else(|| crate::process::login_env()?.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()))
    };
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    managers_with(&lookup, home.as_deref()).into_iter().filter(|m| m.dir.is_dir()).collect()
}

/// mise: `MISE_DATA_DIR`, else `$XDG_DATA_HOME/mise`, else `~/.local/share/mise`
/// (`%LOCALAPPDATA%\mise` on Windows). asdf: `ASDF_DATA_DIR`, else `~/.asdf`.
pub fn managers_with(env: &dyn Fn(&str) -> Option<OsString>, home: Option<&Path>) -> Vec<Manager> {
    let var = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mise = var("MISE_DATA_DIR")
        .or_else(|| var("XDG_DATA_HOME").map(|d| d.join("mise")))
        .or_else(|| if cfg!(windows) { var("LOCALAPPDATA").map(|d| d.join("mise")) } else { None })
        .or_else(|| home.map(|h| h.join(".local/share/mise")));
    let asdf = var("ASDF_DATA_DIR").or_else(|| home.map(|h| h.join(".asdf")));
    let mut out = Vec::new();
    out.extend(mise.map(|dir| Manager { name: MISE, dir }));
    out.extend(asdf.map(|dir| Manager { name: ASDF, dir }));
    out
}

/// Every install of `tool` with the manager it came from, mise's first.
pub fn installs(tool: Tool) -> Vec<(PathBuf, &'static str)> {
    managers().iter().flat_map(|m| m.installs(tool).into_iter().map(|p| (p, m.name))).collect()
}

/// The manager whose installs `path` lies in.
pub fn manager_of(path: &Path) -> Option<&'static str> {
    manager_in(&managers(), path)
}

pub fn manager_in(managers: &[Manager], path: &Path) -> Option<&'static str> {
    managers.iter().find_map(|m| {
        let installs = m.dir.join("installs");
        let real = dunce::canonicalize(&installs).ok();
        (path.starts_with(&installs) || real.is_some_and(|r| path.starts_with(r))).then_some(m.name)
    })
}

/// Whether `path` is a version manager's shim (it picks the version by the working directory).
pub fn is_shim(path: &Path) -> bool {
    path.parent().is_some_and(is_shims_dir)
}

/// Whether `dir` is a version manager's `shims` folder.
pub fn is_shims_dir(dir: &Path) -> bool {
    managers().iter().any(|m| m.shims() == dir)
}

/// Whether `dirs` reach the manager's own executable. A shim is a stub that re-execs it (`mise`
/// prints "failed to execute mise: program not found" without it), so a `PATH` that doesn't is
/// worse with the shims on it than without: every tool call in the child fails.
fn reaches_manager(dirs: &[PathBuf], name: &str, shims: &Path) -> bool {
    let pathext = std::env::var_os("PATHEXT");
    let names = crate::process::executable_names(name, cfg!(windows), pathext.as_deref().and_then(OsStr::to_str));
    dirs.iter().any(|dir| !dir.as_os_str().is_empty() && names.iter().any(|n| dir.join(n).is_file()))
        || shims_link_to_manager(shims, name)
}

/// mise's shims on Unix are symlinks to the `mise` binary itself, so they run without it on `PATH`.
fn shims_link_to_manager(shims: &Path, name: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(shims) else { return false };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_symlink()))
        .take(8)
        .any(|e| std::fs::canonicalize(e.path()).is_ok_and(|t| t.is_file() && t.file_stem() == Some(OsStr::new(name))))
}

/// `path` (a `PATH` value) with the shims of a manager it doesn't reach yet: mise's in
/// front (a mise shim runs the next tool on `PATH` when no version is set), asdf's at the
/// end (an asdf shim fails then). A `PATH` that has a manager's shims or installs already
/// (its shell hook ran) is left as it is for that manager. One that has the shims but not the
/// manager itself loses them: a shell that uninstalled `mise` leaves a `PATH` that would
/// otherwise break every `node`/`npm` it starts.
pub fn path_with_shims(managers: &[Manager], path: &OsStr) -> OsString {
    let mut dirs: Vec<PathBuf> = if path.is_empty() { Vec::new() } else { std::env::split_paths(path).collect() };
    let mut changed = false;
    for m in managers {
        let shims = m.shims();
        let installs = m.dir.join("installs");
        if !reaches_manager(&dirs, m.name, &shims) {
            let before = dirs.len();
            dirs.retain(|d| d != &shims);
            if dirs.len() != before {
                tracing::warn!(target: "ide_core::version_managers", shims = %shims.display(), manager = m.name, "dropped shims: the manager is not on PATH");
                changed = true;
            }
            continue;
        }
        if !shims.is_dir() || dirs.iter().any(|d| d == &shims || d.starts_with(&installs)) {
            continue;
        }
        if m.name == MISE {
            dirs.insert(0, shims);
        } else {
            dirs.push(shims);
        }
        changed = true;
    }
    if !changed {
        return path.to_owned();
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| path.to_owned())
}

