//! Eclipse projects without Maven or Gradle: `.classpath` names the source folders (tests
//! by their `test` attribute), the output folder and the library jars; a Dynamic Web
//! Project's `.settings/org.eclipse.wst.common.component` names the web content folder.
use std::path::{Path, PathBuf};

/// What `.classpath` declares, with project-relative `/`-separated paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EclipseClasspath {
    /// Source folders and whether they hold tests.
    pub sources: Vec<(String, bool)>,
    pub output: Option<String>,
    /// Library jars or class folders (`kind="lib"`), project-relative or absolute.
    pub libraries: Vec<String>,
    /// Eclipse workspace project references (`kind="src" path="/Other"`), by project name.
    pub projects: Vec<String>,
}

/// The value of `name="…"` in a tag's text.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(at) = rest.find(name) {
        let before = rest[..at].chars().last();
        let after = &rest[at + name.len()..];
        rest = after;
        if before.is_some_and(|c| !c.is_whitespace()) {
            continue;
        }
        let Some(after) = after.trim_start().strip_prefix('=') else { continue };
        let after = after.trim_start();
        let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let value = &after[1..];
        let end = value.find(quote)?;
        return Some(unescape(&value[..end]));
    }
    None
}

fn unescape(value: &str) -> String {
    value.replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Each element `<name …>…</name>` or `<name …/>` as (opening tag, inner text).
fn elements<'a>(text: &'a str, name: &str) -> Vec<(&'a str, &'a str)> {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(&open) {
        let from = &rest[at..];
        // `<classpathentry` must not match `<classpathentryX`.
        if !from[open.len()..].starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>') {
            rest = &from[open.len()..];
            continue;
        }
        let Some(end) = from.find('>') else { break };
        let tag = &from[..=end];
        if tag.ends_with("/>") {
            out.push((tag, ""));
            rest = &from[end + 1..];
        } else {
            let body = &from[end + 1..];
            let stop = body.find(&close).unwrap_or(body.len());
            out.push((tag, &body[..stop]));
            rest = &body[stop..];
        }
    }
    out
}

fn clean(path: &str) -> String {
    let p = path.trim().replace('\\', "/");
    let p = p.trim_start_matches("./").trim_end_matches('/');
    p.to_owned()
}

pub fn parse_classpath(text: &str) -> EclipseClasspath {
    let mut out = EclipseClasspath::default();
    for (tag, body) in elements(text, "classpathentry") {
        let (Some(kind), Some(path)) = (attribute(tag, "kind"), attribute(tag, "path")) else { continue };
        let path = clean(&path);
        match kind.as_str() {
            // `/OtherProject` is a reference to another project of the Eclipse workspace.
            "src" if path.starts_with('/') => {
                let name = path.trim_start_matches('/');
                if !name.is_empty() {
                    out.projects.push(name.to_owned());
                }
            }
            "src" if !path.is_empty() => {
                let test = elements(body, "attribute").iter().any(|(a, _)| {
                    attribute(a, "name").as_deref() == Some("test") && attribute(a, "value").as_deref() == Some("true")
                });
                out.sources.push((path, test));
            }
            "output" if !path.is_empty() => out.output = Some(path),
            "lib" if !path.is_empty() => out.libraries.push(path),
            _ => {}
        }
    }
    out
}

/// The folder of the Eclipse workspace project `name`, referenced as `/name` from `dir`: an
/// Eclipse workspace keeps its projects as sibling folders, so look in `dir`'s ancestors up
/// to `boundary`.
pub fn referenced_project(dir: &Path, name: &str, boundary: &Path) -> Option<PathBuf> {
    dir.ancestors().take_while(|ancestor| ancestor.starts_with(boundary)).find_map(|ancestor| {
        let project = ancestor.join(name);
        (project.join(".project").is_file()).then_some(project)
    })
}

/// The project's `.classpath`, unless a Maven or Gradle build owns its model.
pub fn classpath(dir: &Path) -> Option<EclipseClasspath> {
    if ["pom.xml", "build.gradle", "build.gradle.kts"].iter().any(|f| dir.join(f).is_file()) {
        return None;
    }
    std::fs::read_to_string(dir.join(".classpath")).ok().map(|t| parse_classpath(&t))
}

/// The web content folder of a web project: the `wb-resource` deployed at `/`, else a
/// conventional `WebContent` / `WebRoot` / `web` / `src/main/webapp` holding `WEB-INF/web.xml`.
pub fn web_root(dir: &Path) -> Option<String> {
    if let Ok(text) = std::fs::read_to_string(dir.join(".settings/org.eclipse.wst.common.component")) {
        for (tag, _) in elements(&text, "wb-resource") {
            if attribute(tag, "deploy-path").as_deref() == Some("/")
                && let Some(source) = attribute(tag, "source-path")
            {
                let source = clean(source.trim_start_matches('/'));
                if dir.join(&source).is_dir() {
                    return Some(source);
                }
            }
        }
    }
    ["WebContent", "WebRoot", "web", "src/main/webapp"]
        .into_iter()
        .find(|d| dir.join(d).join("WEB-INF/web.xml").is_file())
        .map(str::to_owned)
}

