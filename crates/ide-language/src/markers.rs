//! Root markers: files whose presence in a directory marks a tool's or a
//! framework's project there (`Cargo.toml`, `angular.json`). Language server
//! roots (`root-markers`) and framework modes (`framework-ui-modes`) share them.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// `path` as the project's roots spell it, `inside` telling whether a path is
/// under one. Roots are canonical, while a file can arrive under another
/// spelling (other letter case on macOS, a symlinked folder) and would look
/// outside the project, missing its frameworks' markers.
pub fn project_spelling<'a>(path: &'a Path, inside: impl Fn(&Path) -> bool) -> Cow<'a, Path> {
    if inside(path) {
        return path.into();
    }
    match dunce::canonicalize(path) {
        Ok(canonical) if inside(&canonical) => canonical.into(),
        _ => path.into(),
    }
}

/// The outermost ancestor of `file` containing a root marker, within
/// `project_root` (any ancestor without one: loose files). A directory counts
/// as its own ancestor: a module folder is served like the files in it.
pub fn marked_root(project_root: Option<&Path>, file: &Path, markers: &[String]) -> Option<PathBuf> {
    let mut best = None;
    for dir in file.ancestors().skip(usize::from(!file.is_dir())) {
        if project_root.is_some_and(|root| !dir.starts_with(root)) {
            break;
        }
        if markers.iter().any(|m| has_marker(dir, m)) {
            best = Some(dir.to_path_buf());
        }
    }
    best
}

/// `dir` contains at least one `.ino` regular file.
pub fn is_arduino_sketch_dir(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("ino"))
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
    })
}

/// Nearest enclosing directory of `path` (including `path` when it is already a
/// directory) within `project` that contains a `.ino` file.
pub fn arduino_sketch_root(project: &Path, path: &Path) -> Option<PathBuf> {
    let start = usize::from(!path.is_dir());
    path.ancestors()
        .skip(start)
        .take_while(|dir| dir.starts_with(project))
        .find(|dir| is_arduino_sketch_dir(dir))
        .map(Path::to_path_buf)
}

/// `dir` contains `marker`: a relative path, a file name pattern with one
/// `*` (`*.csproj`), or a TOML or JSON file name (no pattern) and a dotted table
/// or JSON key it must contain (`pyproject.toml#tool.ruff`, `package.json#eslintConfig`,
/// `package.json#devDependencies.tailwindcss`), or a Python dependency file (a name or
/// pattern) and the packages of which it must declare one (`requirements*.txt::flask,jinja2`).
pub(crate) fn has_marker(dir: &Path, marker: &str) -> bool {
    if let Some((file, packages)) = marker.split_once("::") {
        return marker_files(dir, file).any(|file| {
            let Ok(bytes) = std::fs::read(&file) else { return false };
            let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let text = decode(&bytes);
            packages.split(',').any(|p| declares(name, &text, p))
        });
    }
    if let Some((file, table)) = marker.split_once('#') {
        return if file.ends_with(".json") {
            has_json_key(&dir.join(file), table)
        } else {
            has_toml_table(&dir.join(file), table)
        };
    }
    marker_files(dir, marker).next().is_some()
}

/// The paths in `dir` that `marker` (a relative path or a pattern with one `*`) names.
fn marker_files<'a>(dir: &Path, marker: &'a str) -> Box<dyn Iterator<Item = PathBuf> + 'a> {
    let Some((prefix, suffix)) = marker.split_once('*') else {
        return Box::new(Some(dir.join(marker)).filter(|p| p.exists()).into_iter());
    };
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    Box::new(
        entries.filter(move |e| matches_pattern(&e.file_name().to_string_lossy(), prefix, suffix)).map(|e| e.path()),
    )
}

/// A dependency file's text: UTF-16 by its byte order mark (PowerShell's `pip freeze >`),
/// otherwise UTF-8, where bytes of another encoding (a comment in one) only spoil themselves.
fn decode(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        String::from_utf16_lossy(&rest.as_chunks::<2>().0.iter().map(|c| unit(*c)).collect::<Vec<_>>())
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The dependency file `name` declares `package` (lower case, no separators).
/// `pyproject.toml` and `Pipfile` are read as TOML, from their dependency tables only;
/// `requirements*.txt`, `setup.cfg` and `setup.py` line by line.
fn declares(name: &str, text: &str, package: &str) -> bool {
    match name {
        "pyproject.toml" | "Pipfile" => toml::from_str::<toml::Value>(text).is_ok_and(|v| toml_declares(&v, package)),
        _ => text.lines().any(|line| line_declares(line, package)),
    }
}

/// `requirement` (`Flask[async]>=3`) is for `package`, not for `flask-cors`.
fn is_requirement(requirement: &str, package: &str) -> bool {
    let requirement = requirement.trim().to_ascii_lowercase();
    requirement.strip_prefix(package).is_some_and(|rest| {
        let spaced = rest.starts_with(char::is_whitespace);
        let rest = rest.trim_start();
        rest.is_empty()
            || rest.starts_with(['[', '<', '>', '=', '!', '~', ';', '@', '(', ',', '\\'])
            || (spaced && rest.starts_with("--"))
    })
}

fn toml_declares(value: &toml::Value, package: &str) -> bool {
    let get = |path: &str| path.split('.').try_fold(value, |v, key| v.get(key));
    // PEP 621 / 735 arrays of requirements, alone or grouped.
    let listed = |v: Option<&toml::Value>| {
        v.and_then(toml::Value::as_array)
            .is_some_and(|a| a.iter().any(|r| r.as_str().is_some_and(|r| is_requirement(r, package))))
    };
    let grouped =
        |path: &str| get(path).and_then(toml::Value::as_table).is_some_and(|t| t.values().any(|v| listed(Some(v))));
    // Poetry's and Pipenv's tables keyed by package name.
    let keyed = |v: Option<&toml::Value>| {
        v.and_then(toml::Value::as_table).is_some_and(|t| t.keys().any(|k| k.eq_ignore_ascii_case(package)))
    };
    listed(get("project.dependencies"))
        || listed(get("tool.uv.dev-dependencies"))
        || ["project.optional-dependencies", "dependency-groups", "tool.pdm.dev-dependencies"].into_iter().any(grouped)
        || ["tool.poetry.dependencies", "tool.poetry.dev-dependencies", "packages", "dev-packages"]
            .into_iter()
            .any(|path| keyed(get(path)))
        || get("tool.poetry.group")
            .and_then(toml::Value::as_table)
            .is_some_and(|groups| groups.values().any(|g| keyed(g.get("dependencies"))))
}

/// A line of a requirements file or `setup.cfg`, or a quoted requirement in `setup.py`.
// ponytail: no parser for setup.py / setup.cfg; a quoted bare name anywhere but `name` / `keywords` counts.
fn line_declares(line: &str, package: &str) -> bool {
    let line = line.trim();
    if line.starts_with('#') || line.starts_with("name") || line.starts_with("keywords") {
        return false;
    }
    let line = line.split(" #").next().unwrap_or_default().split("\t#").next().unwrap_or_default();
    let line = line.strip_prefix("install_requires").and_then(|l| l.trim_start().strip_prefix('=')).unwrap_or(line);
    is_requirement(line, package) || line.split(['"', '\'']).skip(1).step_by(2).any(|q| is_requirement(q, package))
}

/// `file` parses as TOML and has the dotted `table` (`tool.ruff`).
fn has_toml_table(file: &Path, table: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(file) else { return false };
    let value = match toml::from_str::<toml::Value>(&text) {
        Ok(value) => value,
        Err(e) => {
            tracing::debug!("root marker {}: {e}", file.display());
            return false;
        }
    };
    table.split('.').try_fold(&value, |v, key| v.get(key)).is_some_and(toml::Value::is_table)
}

/// `file` parses as JSON (with comments: `tsconfig.json`) and has the dotted `key` with a value
/// other than `null` or `false`: an object (`eslintConfig`), a dependency's version
/// (`dependencies.tailwindcss`) or a switch that is on (`cmkOptions.enabled`).
fn has_json_key(file: &Path, key: &str) -> bool {
    json_key(file, key, 0).is_some_and(|v| !v.is_null() && v != serde_json::Value::Bool(false))
}

/// The dotted `key` of the JSON `file`. A tsconfig.json / jsconfig.json without it inherits it
/// through `extends` from a local file (`./base`, `../tsconfig.base.json`), the first one defining
/// it winning, as CSS Modules Kit reads `cmkOptions`.
fn json_key(file: &Path, key: &str, depth: usize) -> Option<serde_json::Value> {
    // ponytail: package `extends` (`@tsconfig/node20`) are not resolved; only local files.
    const MAX_DEPTH: usize = 8;
    let text = std::fs::read_to_string(file).ok()?;
    let value = serde_json::from_str::<serde_json::Value>(&ide_core::jsonc::strip(&text)).ok()?;
    if let Some(v) = key.split('.').try_fold(&value, |v, key| v.get(key)) {
        return Some(v.clone());
    }
    let name = file.file_name()?.to_string_lossy();
    if depth >= MAX_DEPTH || !(name.starts_with("tsconfig") || name.starts_with("jsconfig")) {
        return None;
    }
    let extends = match value.get("extends")? {
        serde_json::Value::String(s) => vec![s.as_str()],
        serde_json::Value::Array(a) => a.iter().filter_map(serde_json::Value::as_str).collect(),
        _ => return None,
    };
    extends.into_iter().filter(|e| e.starts_with("./") || e.starts_with("../")).find_map(|e| {
        let base = file.parent()?.join(e);
        let base = if base.is_file() {
            base
        } else {
            base.with_file_name(format!("{}.json", base.file_name()?.to_string_lossy()))
        };
        json_key(&base, key, depth + 1)
    })
}

/// `path` is (or, after its creation or removal, was) a root marker of the
/// directory above it.
pub(crate) fn is_marker_path(path: &Path, marker: &str) -> bool {
    let marker = marker.split_once("::").or_else(|| marker.split_once('#')).map_or(marker, |(file, _)| file);
    match marker.split_once('*') {
        None => path.ends_with(marker),
        Some((prefix, suffix)) => {
            path.file_name().is_some_and(|name| matches_pattern(&name.to_string_lossy(), prefix, suffix))
        }
    }
}

fn matches_pattern(name: &str, prefix: &str, suffix: &str) -> bool {
    name.len() >= prefix.len() + suffix.len() && name.starts_with(prefix) && name.ends_with(suffix)
}

