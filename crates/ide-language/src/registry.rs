use crate::LanguageConfig;
use ide_core::settings::{FileSettings, FileTypeAssociation};
use ide_core::{IdeError, IdeResult, LanguageId};
use parking_lot::RwLock;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Built-in definitions, embedded at compile time. Add new languages here.
const BUILTIN: &[(&str, &str)] = &[
    ("arduino", include_str!("../../../languages/arduino.toml")),
    ("arkts", include_str!("../../../languages/arkts.toml")),
    ("asciidoc", include_str!("../../../languages/asciidoc.toml")),
    ("astro", include_str!("../../../languages/astro.toml")),
    ("asm", include_str!("../../../languages/asm.toml")),
    ("axaml", include_str!("../../../languages/axaml.toml")),
    ("bat", include_str!("../../../languages/bat.toml")),
    ("blade", include_str!("../../../languages/blade.toml")),
    ("c", include_str!("../../../languages/c.toml")),
    ("clojure", include_str!("../../../languages/clojure.toml")),
    ("cmake", include_str!("../../../languages/cmake.toml")),
    ("cpp", include_str!("../../../languages/cpp.toml")),
    ("csharp", include_str!("../../../languages/csharp.toml")),
    ("css", include_str!("../../../languages/css.toml")),
    ("d", include_str!("../../../languages/d.toml")),
    ("dart", include_str!("../../../languages/dart.toml")),
    ("diff", include_str!("../../../languages/diff.toml")),
    ("django-html", include_str!("../../../languages/django-html.toml")),
    ("dockerfile", include_str!("../../../languages/dockerfile.toml")),
    ("dotenv", include_str!("../../../languages/dotenv.toml")),
    ("elixir", include_str!("../../../languages/elixir.toml")),
    ("erb", include_str!("../../../languages/erb.toml")),
    ("erlang", include_str!("../../../languages/erlang.toml")),
    ("freemarker", include_str!("../../../languages/freemarker.toml")),
    ("fsharp", include_str!("../../../languages/fsharp.toml")),
    ("fsharp-signature", include_str!("../../../languages/fsharp-signature.toml")),
    ("gitattributes", include_str!("../../../languages/gitattributes.toml")),
    ("gdscript", include_str!("../../../languages/gdscript.toml")),
    ("gdshader", include_str!("../../../languages/gdshader.toml")),
    ("go", include_str!("../../../languages/go.toml")),
    ("gotmpl", include_str!("../../../languages/gotmpl.toml")),
    ("gherkin", include_str!("../../../languages/gherkin.toml")),
    ("gomod", include_str!("../../../languages/gomod.toml")),
    ("gowork", include_str!("../../../languages/gowork.toml")),
    ("godot-resource", include_str!("../../../languages/godot-resource.toml")),
    ("graphql", include_str!("../../../languages/graphql.toml")),
    ("groovy", include_str!("../../../languages/groovy.toml")),
    ("haskell", include_str!("../../../languages/haskell.toml")),
    ("hcl", include_str!("../../../languages/hcl.toml")),
    ("helm-template", include_str!("../../../languages/helm-template.toml")),
    ("hlsl", include_str!("../../../languages/hlsl.toml")),
    ("html", include_str!("../../../languages/html.toml")),
    ("http", include_str!("../../../languages/http.toml")),
    ("ignore", include_str!("../../../languages/ignore.toml")),
    ("ini", include_str!("../../../languages/ini.toml")),
    ("java", include_str!("../../../languages/java.toml")),
    ("jinja", include_str!("../../../languages/jinja.toml")),
    ("jinja-html", include_str!("../../../languages/jinja-html.toml")),
    ("javascript", include_str!("../../../languages/javascript.toml")),
    ("javascriptreact", include_str!("../../../languages/javascriptreact.toml")),
    ("json", include_str!("../../../languages/json.toml")),
    ("jsonc", include_str!("../../../languages/jsonc.toml")),
    ("jsp", include_str!("../../../languages/jsp.toml")),
    ("julia", include_str!("../../../languages/julia.toml")),
    ("kotlin", include_str!("../../../languages/kotlin.toml")),
    ("latex", include_str!("../../../languages/latex.toml")),
    ("less", include_str!("../../../languages/less.toml")),
    ("log", include_str!("../../../languages/log.toml")),
    ("lua", include_str!("../../../languages/lua.toml")),
    ("makefile", include_str!("../../../languages/makefile.toml")),
    ("markdown", include_str!("../../../languages/markdown.toml")),
    ("mdx", include_str!("../../../languages/mdx.toml")),
    ("nix", include_str!("../../../languages/nix.toml")),
    ("objective-c", include_str!("../../../languages/objective-c.toml")),
    ("objective-cpp", include_str!("../../../languages/objective-cpp.toml")),
    ("ocaml", include_str!("../../../languages/ocaml.toml")),
    ("ocaml-interface", include_str!("../../../languages/ocaml-interface.toml")),
    ("odin", include_str!("../../../languages/odin.toml")),
    ("perl", include_str!("../../../languages/perl.toml")),
    ("php", include_str!("../../../languages/php.toml")),
    ("plaintext", include_str!("../../../languages/plaintext.toml")),
    ("powershell", include_str!("../../../languages/powershell.toml")),
    ("prisma", include_str!("../../../languages/prisma.toml")),
    ("properties", include_str!("../../../languages/properties.toml")),
    ("proto", include_str!("../../../languages/proto.toml")),
    ("python", include_str!("../../../languages/python.toml")),
    ("r", include_str!("../../../languages/r.toml")),
    ("razor", include_str!("../../../languages/razor.toml")),
    ("restructuredtext", include_str!("../../../languages/restructuredtext.toml")),
    ("ruby", include_str!("../../../languages/ruby.toml")),
    ("rust", include_str!("../../../languages/rust.toml")),
    ("sass", include_str!("../../../languages/sass.toml")),
    ("scala", include_str!("../../../languages/scala.toml")),
    ("scss", include_str!("../../../languages/scss.toml")),
    ("shaderlab", include_str!("../../../languages/shaderlab.toml")),
    ("shellscript", include_str!("../../../languages/shellscript.toml")),
    ("slint", include_str!("../../../languages/slint.toml")),
    ("sql", include_str!("../../../languages/sql.toml")),
    ("svelte", include_str!("../../../languages/svelte.toml")),
    ("strings", include_str!("../../../languages/strings.toml")),
    ("swift", include_str!("../../../languages/swift.toml")),
    ("t4", include_str!("../../../languages/t4.toml")),
    ("terraform", include_str!("../../../languages/terraform.toml")),
    ("terraform-vars", include_str!("../../../languages/terraform-vars.toml")),
    ("textproto", include_str!("../../../languages/textproto.toml")),
    ("toml", include_str!("../../../languages/toml.toml")),
    ("twig", include_str!("../../../languages/twig.toml")),
    ("typescript", include_str!("../../../languages/typescript.toml")),
    ("typescriptreact", include_str!("../../../languages/typescriptreact.toml")),
    ("typst", include_str!("../../../languages/typst.toml")),
    ("vue", include_str!("../../../languages/vue.toml")),
    ("wgsl", include_str!("../../../languages/wgsl.toml")),
    ("xcconfig", include_str!("../../../languages/xcconfig.toml")),
    ("xml", include_str!("../../../languages/xml.toml")),
    ("uss", include_str!("../../../languages/uss.toml")),
    ("uxml", include_str!("../../../languages/uxml.toml")),
    ("yaml", include_str!("../../../languages/yaml.toml")),
    ("zig", include_str!("../../../languages/zig.toml")),
];

pub struct LanguageRegistry {
    /// Built-in definitions and the user's `languages/*.toml`.
    base: Vec<LanguageConfig>,
    state: RwLock<Arc<State>>,
    file_types: RwLock<FileTypes>,
}

/// The effective definitions and their lookup tables (the user's file types applied).
struct State {
    languages: Vec<LanguageConfig>,
    tables: Tables,
}

/// The user's file type associations (Settings › Editor › File Types) and
/// per-file overrides (Override File Type), resolved for one project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileTypes {
    /// Language id → patterns added to / removed from its definition.
    pub associations: BTreeMap<String, FileTypeAssociation>,
    /// Absolute path → language id.
    pub overrides: HashMap<PathBuf, LanguageId>,
}

impl FileTypes {
    /// From `files.fileTypes` / `files.fileTypeOverrides`; relative override paths resolve against `root`.
    pub fn from_settings(files: &FileSettings, root: Option<&Path>) -> Self {
        let overrides = files
            .file_type_overrides
            .iter()
            .filter(|(_, lang)| !lang.trim().is_empty())
            .filter_map(|(path, lang)| {
                let p = Path::new(path.as_str());
                let abs = if p.is_absolute() { p.to_path_buf() } else { root?.join(p) };
                Some((abs, LanguageId::new(lang.trim())))
            })
            .collect();
        Self { associations: files.file_types.clone(), overrides }
    }
}

#[derive(Default)]
struct Tables {
    by_ext: HashMap<String, usize>,
    by_name: HashMap<String, usize>,
    /// File-name patterns with wildcards, e.g. `Dockerfile.*`, `tsconfig.*.json`; the user's first.
    name_globs: Vec<(String, usize)>,
    /// Interpreter names of user hashbang patterns.
    hashbangs: Vec<(String, usize)>,
    first_line: Vec<(regex_lite::Regex, usize)>,
    overrides: HashMap<PathBuf, usize>,
    /// Extensions the user's File Types associate.
    user_exts: HashSet<String>,
}

/// How a file name pattern is looked up.
enum Pattern<'a> {
    /// `*.ext` (lower-cased).
    Ext(String),
    Name(&'a str),
    Glob(&'a str),
}

fn classify(pattern: &str) -> Pattern<'_> {
    let wild = |s: &str| s.contains(['*', '?']);
    match pattern.strip_prefix("*.") {
        Some(ext) if !ext.is_empty() && !wild(ext) => Pattern::Ext(ext.to_ascii_lowercase()),
        _ if wild(pattern) => Pattern::Glob(pattern),
        _ => Pattern::Name(pattern),
    }
}

impl Tables {
    fn build(languages: &[LanguageConfig], file_types: &FileTypes) -> Self {
        let mut t = Tables::default();
        let index_of = |id: &str| languages.iter().position(|l| l.id.as_str() == id);
        let removed = |l: &LanguageConfig, pattern: &str| {
            file_types.associations.get(l.id.as_str()).is_some_and(|a| {
                a.removed_patterns.iter().any(|r| r.trim() == pattern || r.trim().eq_ignore_ascii_case(pattern))
            })
        };
        let mut builtin_globs = Vec::new();
        for (i, l) in languages.iter().enumerate() {
            for ext in &l.extensions {
                if !removed(l, &format!("*.{ext}")) {
                    t.by_ext.insert(ext.to_ascii_lowercase(), i);
                }
            }
            for name in l.filenames.iter().filter(|n| !removed(l, n)) {
                if name.contains(['*', '?']) {
                    builtin_globs.push((name.clone(), i));
                } else {
                    t.by_name.insert(name.clone(), i);
                }
            }
            if let Some(pattern) = l.first_line.as_deref() {
                match regex_lite::Regex::new(pattern) {
                    Ok(re) => t.first_line.push((re, i)),
                    Err(e) => tracing::warn!("language {}: invalid first-line pattern: {e}", l.id),
                }
            }
        }
        // The user's patterns win over the definitions'.
        let mut user_globs = Vec::new();
        for (id, assoc) in &file_types.associations {
            let Some(i) = index_of(id) else { continue };
            for pattern in assoc.patterns.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
                match classify(pattern) {
                    Pattern::Ext(ext) => {
                        t.user_exts.insert(ext.clone());
                        t.by_ext.insert(ext, i);
                    }
                    Pattern::Name(name) => {
                        t.by_name.insert(name.to_owned(), i);
                    }
                    Pattern::Glob(glob) => user_globs.push((glob.to_owned(), i)),
                }
            }
            for h in assoc.hashbangs.iter().map(|h| h.trim()).filter(|h| !h.is_empty()) {
                t.hashbangs.push((h.to_owned(), i));
            }
        }
        // More specific (longer) patterns first: `tsconfig.*.json` before `*.json`-like ones.
        user_globs.sort_by_key(|(p, _): &(String, usize)| std::cmp::Reverse(p.len()));
        builtin_globs.sort_by_key(|(p, _): &(String, usize)| std::cmp::Reverse(p.len()));
        t.name_globs = user_globs.into_iter().chain(builtin_globs).collect();
        t.overrides =
            file_types.overrides.iter().filter_map(|(p, id)| Some((p.clone(), index_of(id.as_str())?))).collect();
        t
    }
}

/// Whether the `#!` line runs `interpreter` (`#!/usr/bin/env node`, `#!/bin/node -x` for `node`).
fn hashbang_runs(line: &str, interpreter: &str) -> bool {
    let Some(rest) = line.strip_prefix("#!") else { return false };
    rest.split(|c: char| c.is_whitespace() || c == '/').any(|token| token == interpreter)
}

impl LanguageRegistry {
    /// Loads the built-in definitions plus `*.toml` overrides from `user_dir`
    /// (a user file with the same `id` replaces the built-in one).
    pub fn load(user_dir: Option<&Path>) -> IdeResult<Self> {
        let mut configs = Vec::new();
        for (name, src) in BUILTIN {
            configs.push(parse(src).map_err(|e| IdeError::internal(format!("languages/{name}.toml: {e}")))?);
        }
        if let Some(dir) = user_dir.filter(|d| d.is_dir()) {
            for entry in std::fs::read_dir(dir)?.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "toml") {
                    match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|s| parse(&s)) {
                        Ok(cfg) => configs.push(cfg),
                        Err(e) => tracing::warn!("ignoring {}: {e}", path.display()),
                    }
                }
            }
        }
        Ok(Self::from_configs(configs))
    }

    /// Builds a registry from explicit configs; later entries override earlier ones by id.
    pub fn from_configs(configs: Vec<LanguageConfig>) -> Self {
        let mut languages: Vec<LanguageConfig> = Vec::new();
        for cfg in configs {
            match languages.iter_mut().find(|l| l.id == cfg.id) {
                Some(existing) => *existing = cfg,
                None => languages.push(cfg),
            }
        }
        let tables = Tables::build(&languages, &FileTypes::default());
        let state = State { languages: languages.clone(), tables };
        Self {
            base: languages,
            state: RwLock::new(Arc::new(state)),
            file_types: RwLock::default(),
        }
    }

    /// A registry with the same definitions and no user file types (one per project).
    pub fn fork(&self) -> Self {
        Self::from_configs(self.base.clone())
    }

    /// The current effective state.
    fn state(&self) -> Arc<State> {
        self.state.read().clone()
    }

    fn build(&self, file_types: &FileTypes) -> State {
        let languages = self.base.clone();
        let tables = Tables::build(&languages, file_types);
        State { languages, tables }
    }

    /// A copy with the same definitions and file types (to compare detection before / after a change).
    pub fn snapshot(&self) -> Self {
        let copy = self.fork();
        copy.set_file_types(self.file_types.read().clone());
        copy
    }

    /// Applies the user's file types; returns whether they changed.
    pub fn set_file_types(&self, file_types: FileTypes) -> bool {
        let mut current = self.file_types.write();
        if *current == file_types {
            return false;
        }
        let state = self.build(&file_types);
        *self.state.write() = Arc::new(state);
        *current = file_types;
        true
    }

    /// Built-in and user definitions.
    pub fn all(&self) -> Vec<LanguageConfig> {
        self.state().languages.clone()
    }

    pub fn get(&self, id: &LanguageId) -> Option<LanguageConfig> {
        self.state().languages.iter().find(|l| &l.id == id).cloned()
    }

    /// The `languageId` the server named `server` is told for a `language`
    /// document: its `language-id` there, else the language's own id.
    pub fn server_language_id(&self, language: &LanguageId, server: &str) -> String {
        let state = self.state();
        state
            .languages
            .iter()
            .find(|l| &l.id == language)
            .and_then(|l| l.language_servers.iter().find(|s| s.name == server))
            .and_then(|s| s.language_id.clone())
            .unwrap_or_else(|| language.as_str().to_owned())
    }

    /// The `framework-ui-modes` mode of a `language` file at `path`: the first
    /// whose root marker is in a directory above it, up to `project_root` (any
    /// directory without one: loose files). `None` keeps the language's own
    /// `ui-mode`.
    pub fn framework_ui_mode(&self, language: &LanguageId, path: &Path, project_root: Option<&Path>) -> Option<String> {
        let state = self.state();
        let cfg = state.languages.iter().find(|l| &l.id == language)?;
        let path = &*crate::project_spelling(path, |p| project_root.is_none_or(|root| p.starts_with(root)));
        cfg.framework_ui_modes
            .iter()
            .find(|f| crate::marked_root(project_root, path, &f.root_markers).is_some())
            .map(|f| f.ui_mode.clone())
    }

    /// Creating or removing `path` can change a file's `framework_ui_mode` or its
    /// language (`framework-files`): it is a framework's root marker.
    pub fn is_framework_marker(&self, path: &Path) -> bool {
        let state = self.state();
        let modes = state.languages.iter().flat_map(|l| &l.framework_ui_modes).map(|f| &f.root_markers);
        let files = state.languages.iter().flat_map(|l| &l.framework_files);
        let files = files.flat_map(|f| [&f.root_markers, &f.exclude_markers]);
        modes.chain(files).flatten().any(|m| crate::markers::is_marker_path(path, m))
    }

    /// Editing `path` in place can change a file's language: a `framework-files` marker
    /// that reads its content (`requirements*.txt::flask`).
    pub fn is_content_marker(&self, path: &Path) -> bool {
        let state = self.state();
        let files = state.languages.iter().flat_map(|l| &l.framework_files);
        files
            .flat_map(|f| f.root_markers.iter().chain(&f.exclude_markers))
            .any(|m| m.contains("::") && crate::markers::is_marker_path(path, m))
    }

    /// Detects by Override File Type, exact file name, then file-name pattern
    /// (`Dockerfile.*`), then extension (longest compound first, e.g. `d.ts`),
    /// then hashbang / first line and toolchain headers; falls back to plaintext. The user's patterns
    /// win over the definitions'.
    pub fn detect(&self, path: &Path, first_line: Option<&str>) -> LanguageId {
        let state = self.state();
        let (t, languages) = (&state.tables, &state.languages);
        if !t.overrides.is_empty()
            && let Some(&i) = t.overrides.get(path)
        {
            return languages[i].id.clone();
        }
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if let Some(&i) = t.by_name.get(file_name) {
            return languages[i].id.clone();
        }
        if let Some((_, i)) = t.name_globs.iter().find(|(p, _)| wildcard_match(p, file_name)) {
            return languages[*i].id.clone();
        }
        let user_ext = file_name
            .to_ascii_lowercase()
            .match_indices('.')
            .any(|(dot, _)| t.user_exts.contains(&file_name[dot + 1..].to_ascii_lowercase()));
        let framework_language = |root_marker_in_parent| {
            languages.iter().find(|l| {
                l.framework_files
                    .iter()
                    .filter(|f| !(user_ext && is_nearest(f)))
                    .any(|f| f.root_marker_in_parent == root_marker_in_parent && is_framework_file(f, path))
            })
        };
        if let Some(l) = framework_language(true).or_else(|| framework_language(false)) {
            return l.id.clone();
        }
        let lower = file_name.to_ascii_lowercase();
        let mut rest = lower.as_str();
        while let Some(dot) = rest.find('.') {
            rest = &rest[dot + 1..];
            if let Some(&i) = t.by_ext.get(rest) {
                return languages[i].id.clone();
            }
        }
        if let Some(line) = first_line {
            if let Some((_, i)) = t.hashbangs.iter().find(|(h, _)| hashbang_runs(line, h)) {
                return languages[*i].id.clone();
            }
            if let Some((_, i)) = t.first_line.iter().find(|(re, _)| re.is_match(line)) {
                return languages[*i].id.clone();
            }
        }
        if is_cpp_toolchain_header(path, file_name)
            && let Some(cpp) = languages.iter().find(|l| l.id.as_str() == "cpp")
        {
            return cpp.id.clone();
        }
        LanguageId::plain_text()
    }
}

fn is_cpp_toolchain_header(path: &Path, name: &str) -> bool {
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') {
        return false;
    }
    let named = |dir: &Path, expected: &str| {
        dir.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.eq_ignore_ascii_case(expected))
    };
    path.ancestors().skip(1).any(|dir| {
        // libstdc++ and libc++ use include/c++; MSVC uses MSVC/<version>/include.
        (named(dir, "c++") && dir.parent().is_some_and(|parent| named(parent, "include")))
            || (named(dir, "include") && dir.parent().and_then(Path::parent).is_some_and(|p| named(p, "MSVC")))
    })
}

/// `path` has a listed extension and lies under a matching folder with a root marker.
fn is_framework_file(files: &crate::FrameworkFiles, path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else { return false };
    if !files.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
        return false;
    }
    let mut folders =
        path.ancestors().skip(1).filter(|dir| dir.file_name().is_some_and(|name| name == files.folder.as_str()));
    if files.root_marker_in_parent {
        folders
            .filter_map(Path::parent)
            .any(|parent| crate::marked_root(Some(parent), parent, &files.root_markers).is_some())
    } else if is_nearest(files) {
        folders.next().is_some_and(|folder| nearest_declares(files, folder))
    } else {
        folders.next().is_some_and(|folder| crate::marked_root(None, folder, &files.root_markers).is_some())
    }
}

fn is_nearest(files: &crate::FrameworkFiles) -> bool {
    !files.exclude_markers.is_empty() || !files.stop_markers.is_empty()
}

/// The nearest directory from `folder` up with an exclude, root or stop marker has a root marker.
fn nearest_declares(files: &crate::FrameworkFiles, folder: &Path) -> bool {
    let home = std::env::home_dir();
    let has = |dir: &Path, markers: &[String]| markers.iter().any(|m| crate::markers::has_marker(dir, m));
    for dir in folder.ancestors().take_while(|dir| Some(*dir) != home.as_deref()) {
        if has(dir, &files.exclude_markers) {
            return false;
        }
        if has(dir, &files.root_markers) {
            return true;
        }
        if has(dir, &files.stop_markers) {
            return false;
        }
    }
    false
}

/// `*` matches any (possibly empty) run of characters, `?` exactly one; everything else is literal.
pub fn wildcard_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0, 0);
    // Position after the last `*` and the name position it is matched up to.
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi + 1, ni));
            pi += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

fn parse(src: &str) -> Result<LanguageConfig, String> {
    toml::from_str(src).map_err(|e| e.to_string())
}

