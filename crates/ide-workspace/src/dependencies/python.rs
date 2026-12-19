//! Python requirements in `requirements*.txt` and `pyproject.toml`. Whether one is
//! satisfied is up to the interpreter: markers depend on it.
use super::ManifestDependency;
use std::path::Path;
use toml_edit::{Document, Item, TableLike};

/// `requirements.txt`, `requirements-dev.txt`, `requirements_test.txt`.
pub fn is_requirements_file(name: &str) -> bool {
    name.starts_with("requirements") && name.ends_with(".txt")
}

#[derive(Clone, Debug)]
pub struct PythonRequirement {
    /// `requirement` is the PEP 508 string and `from..to` its UTF-16 span.
    pub dependency: ManifestDependency,
    /// The requirements-file line that installs it (with its `--hash`es); `None` when pip
    /// alone wouldn't install it from where the project means (uv sources, own indexes).
    pub install: Option<String>,
}

#[derive(Debug, Default)]
pub struct PythonManifest {
    pub requirements: Vec<PythonRequirement>,
    /// Options every install from this file needs (`--index-url`, `-c <absolute path>`,
    /// `--require-hashes`), including those of files it includes with `-r`.
    pub options: Vec<String>,
}

/// The requirements of the manifest `path`, whose text is `text`; `read` loads files it includes.
pub fn manifest(path: &Path, text: &str, read: &dyn Fn(&Path) -> Option<String>) -> PythonManifest {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let dir = path.parent().unwrap_or(Path::new(""));
    if name == "pyproject.toml" {
        pyproject(text)
    } else if is_requirements_file(name) {
        let mut manifest = PythonManifest::default();
        requirements_txt(text, dir, read, 0, &mut manifest);
        manifest
    } else {
        PythonManifest::default()
    }
}

/// PEP 503: `Typing_Extensions` and `typing.extensions` are `typing-extensions`.
fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

const ARCHIVES: [&str; 11] =
    [".whl", ".zip", ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz", ".tar.xz", ".txz", ".tar.lz", ".tlz"];

/// The distribution name a requirement starts with, if it names one (not a URL, path or archive).
fn named(requirement: &str) -> Option<String> {
    let end = requirement
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(requirement.len());
    let name = requirement[..end].trim_end_matches(['.', '-', '_']);
    let rest = requirement[end..].trim_start();
    let direct = rest.starts_with('@');
    if name.is_empty()
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || rest.starts_with([':', '/', '\\'])
        || !direct && ARCHIVES.iter().any(|ext| requirement.to_ascii_lowercase().ends_with(ext))
        || requirement.contains("://") && !direct && !rest.starts_with('[')
    {
        return None;
    }
    Some(name.to_owned())
}

fn utf16(text: &str, byte: usize) -> u32 {
    text[..byte].encode_utf16().count() as u32
}

/// pip's logical lines: a line ending in `\` continues on the next, except a comment line.
/// Each comes with the byte offset in `text` of every byte it keeps.
fn logical_lines(text: &str) -> Vec<(String, Vec<usize>)> {
    let mut out = Vec::new();
    let mut joined = String::new();
    let mut origin = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let comment = body.trim_start().starts_with('#');
        let continued = body.ends_with('\\') && !comment;
        let kept = if continued { &body[..body.len() - 1] } else { body };
        joined.push_str(kept);
        origin.extend(start..start + kept.len());
        start += line.len();
        if !continued {
            out.push((std::mem::take(&mut joined), std::mem::take(&mut origin)));
        }
    }
    if !joined.is_empty() {
        out.push((joined, origin));
    }
    out
}

/// The line without its comment: `#` at the start or after whitespace.
fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let cut = (0..bytes.len())
        .find(|&i| bytes[i] == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()))
        .unwrap_or(line.len());
    line[..cut].trim_end()
}

/// A line split the way pip splits option lines (POSIX `shlex.split`); `None` on an unclosed quote.
fn shlex_split(line: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut token = String::new();
    let mut open = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                open = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => token.push(c),
                    }
                }
            }
            '"' => {
                open = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => {
                            let next = chars.next()?;
                            if !matches!(next, '\\' | '"' | '$' | '`') {
                                token.push('\\');
                            }
                            token.push(next);
                        }
                        c => token.push(c),
                    }
                }
            }
            '\\' => {
                open = true;
                token.extend(chars.next());
            }
            c if c.is_whitespace() => {
                if open {
                    out.push(std::mem::take(&mut token));
                    open = false;
                }
            }
            c => {
                open = true;
                token.push(c);
            }
        }
    }
    if open {
        out.push(token);
    }
    Some(out)
}

/// `shlex.quote`: `value` as one token of an option line.
fn shlex_quote(value: &str) -> String {
    if !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./_-".contains(c)) {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// The value of option `short`/`long`: `-c x`, `-cx`, `--constraint x`, `--constraint=x`, quotes removed.
fn option_value(line: &str, short: &str, long: &str) -> Option<String> {
    let mut tokens = shlex_split(line)?.into_iter();
    let first = tokens.next()?;
    if first == short || first == long {
        return tokens.next();
    }
    first
        .strip_prefix(&format!("{long}="))
        .or_else(|| first.strip_prefix(short).filter(|v| !v.is_empty()))
        .map(str::to_owned)
}

fn is_local(value: &str) -> bool {
    !value.contains("://")
}

/// An option line made independent of the folder pip runs in: local paths of `-c`, `-f` and
/// the index options absolute against the file's folder,
/// quoted for pip and with forward slashes (pip's splitting eats Windows backslashes).
fn absolute_option(line: &str, dir: &Path) -> String {
    const PATHS: [(&str, &str); 4] = [
        ("-c", "--constraint"),
        ("-f", "--find-links"),
        ("-i", "--index-url"),
        // No short form.
        ("--extra-index-url", "--extra-index-url"),
    ];
    for (short, long) in PATHS {
        if let Some(value) = option_value(line, short, long).filter(|v| is_local(v) && Path::new(v).is_relative()) {
            let path = dir.join(value).to_string_lossy().into_owned();
            let path = if cfg!(windows) { path.replace('\\', "/") } else { path };
            return format!("{long} {}", shlex_quote(&path));
        }
    }
    line.to_owned()
}

/// A direct reference to a relative `file:` URL resolves against pip's working folder, which
/// isn't the project's when the IDE installs.
fn relative_file_url(requirement: &str) -> bool {
    requirement.split_once('@').is_some_and(|(_, url)| {
        let url = url.trim_start();
        url.starts_with("file:") && !url.starts_with("file:/")
    })
}

fn requirements_txt(
    text: &str,
    dir: &Path,
    read: &dyn Fn(&Path) -> Option<String>,
    depth: usize,
    out: &mut PythonManifest,
) {
    for (line, origin) in logical_lines(text) {
        let content = strip_comment(&line);
        let lead = content.len() - content.trim_start().len();
        let content = content.trim_start();
        if content.is_empty() {
            continue;
        }
        if content.starts_with('-') {
            if let Some(value) = option_value(content, "-r", "--requirement") {
                // An included file's options apply to the whole install; its requirements belong to it.
                let file = dir.join(&value);
                if depth < 8
                    && is_local(&value)
                    && let Some(included) = read(&file)
                {
                    let mut nested = PythonManifest::default();
                    requirements_txt(&included, file.parent().unwrap_or(dir), read, depth + 1, &mut nested);
                    out.options.extend(nested.options);
                }
            } else if option_value(content, "-e", "--editable").is_none() {
                out.options.push(absolute_option(content, dir));
            }
            continue;
        }
        if depth > 0 {
            continue;
        }
        // Per-requirement options (`--hash`) start at the first whitespace-separated `-` token.
        let requirement_len = content
            .char_indices()
            .find(|&(i, c)| c == '-' && i > 0 && content.as_bytes()[i - 1].is_ascii_whitespace())
            .map_or(content.len(), |(i, _)| i);
        let requirement = content[..requirement_len].trim_end();
        let Some(package) = named(requirement) else { continue };
        let end = lead + requirement.len();
        out.requirements.push(PythonRequirement {
            dependency: ManifestDependency {
                package,
                requirement: requirement.to_owned(),
                from: utf16(text, origin[lead]),
                to: utf16(text, origin[end - 1] + 1),
            },
            install: (!relative_file_url(requirement)).then(|| content.to_owned()),
        });
    }
}

/// Only `[project].dependencies`: extras and dependency groups are optional by design.
fn pyproject(text: &str) -> PythonManifest {
    let Ok(doc) = text.parse::<Document<String>>() else { return PythonManifest::default() };
    let Some(project) = doc.get("project").and_then(Item::as_table_like) else { return PythonManifest::default() };
    let own = project.get("name").and_then(Item::as_str).map(normalize);
    let tool = |path: &[&str]| -> Option<&Item> {
        path.iter().try_fold(doc.get("tool")?, |item, key| item.as_table_like()?.get(key))
    };
    // Packages the project gets from its own indexes, which a plain pip install wouldn't use.
    let own_index = [
        &["uv", "index"][..],
        &["uv", "index-url"],
        &["uv", "extra-index-url"],
        &["uv", "find-links"],
        &["uv", "no-index"],
        &["poetry", "source"],
        &["pdm", "source"],
    ]
    .iter()
    .any(|path| tool(path).is_some());
    let sources = tool(&["uv", "sources"]).and_then(Item::as_table_like);
    let source = |name: &str| -> Option<&Item> {
        let sources: &dyn TableLike = sources?;
        sources.iter().find(|(key, _)| normalize(key) == name).map(|(_, item)| item)
    };
    let mut out = PythonManifest::default();
    let Some(array) = project.get("dependencies").and_then(Item::as_array) else { return out };
    for value in array.iter() {
        let (Some(requirement), Some(span)) = (value.as_str(), value.span()) else { continue };
        let Some(raw) = text.get(span.clone()) else { continue };
        let requirement = requirement.trim();
        let Some(package) = named(requirement) else { continue };
        let name = normalize(&package);
        let source = source(&name);
        let member = source.and_then(|s| s.get("workspace")).and_then(Item::as_bool) == Some(true);
        if own.as_deref() == Some(name.as_str()) || member {
            continue;
        }
        let delimiter = if raw.starts_with("\"\"\"") || raw.starts_with("'''") { 3 } else { 1 };
        out.requirements.push(PythonRequirement {
            dependency: ManifestDependency {
                package,
                requirement: requirement.to_owned(),
                from: utf16(text, span.start + delimiter),
                to: utf16(text, span.end - delimiter),
            },
            install: (!own_index && source.is_none() && !relative_file_url(requirement))
                .then(|| requirement.to_owned()),
        });
    }
    out
}

