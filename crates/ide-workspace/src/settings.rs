use ide_core::settings::{ProjectStructureSettings, Settings};
use ide_core::{IdeError, IdeResult, project_dir};
use parking_lot::RwLock;
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Table, TableLike};

/// The UI languages the frontend ships (`LOCALES` in `src/platform/i18n.ts`).
pub const UI_LOCALES: &[&str] = &["en", "zh", "zh-TW", "ko", "fr", "pl", "pt", "es", "tr", "ru"];

/// Maps an OS language tag (`tr-TR`, `fr_CA.UTF-8`, `zh-Hant-HK`) to one of [`UI_LOCALES`], English otherwise.
pub fn ui_locale_for(language: &str) -> &'static str {
    let normalized = language.trim().to_ascii_lowercase();
    let mut parts = normalized.split(['-', '_', '.', '@']);
    let base = parts.next().unwrap_or_default();
    if base == "zh" {
        return if matches!(parts.next(), Some("tw" | "hk" | "mo" | "hant")) { "zh-TW" } else { "zh" };
    }
    UI_LOCALES.iter().copied().find(|locale| *locale == base).unwrap_or("en")
}

/// Seeds `appearance.locale` from the OS language when the profile has no global settings yet.
pub fn initialize_global_locale(config_dir: &Path, system_language: impl FnOnce() -> Option<String>) -> io::Result<()> {
    let file = config_dir.join(PROJECT_FILE);
    match std::fs::symlink_metadata(&file) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut settings = tempfile::NamedTempFile::new_in(config_dir)?;
    let mut appearance = Table::new();
    appearance["locale"] = toml_edit::value(ui_locale_for(&system_language().unwrap_or_default()));
    let mut document = DocumentMut::new();
    document["appearance"] = Item::Table(appearance);
    settings.write_all(document.to_string().as_bytes())?;
    match settings.persist_noclobber(file) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}

/// Layered settings: defaults → `<app-config>/settings.toml` → `<project>/.openidea/settings.toml`.
/// Writes go through `toml_edit` so user comments survive.
///
/// TOML keys use the camelCase names of the serde [`Settings`] struct, e.g.
/// `[editor]` / `fontSize = 14`. A layer that fails to parse is logged and
/// ignored as a whole; a value of the wrong type only falls back that key to
/// the default, and is logged with its key path.
const PROJECT_FILE: &str = "settings.toml";

pub struct SettingsStore {
    global_file: PathBuf,
    project_file: Option<PathBuf>,
    effective: RwLock<Settings>,
    warnings: RwLock<Vec<SettingsWarning>>,
    /// `effective` without `contributions`: what the Settings dialog shows and writes from.
    own: RwLock<Settings>,
    /// The Project Structure plugins contribute (`project-structure.set`), by plugin id: kept in
    /// memory only and merged under the files' own ([`with_contributions`]).
    contributions: RwLock<BTreeMap<String, ProjectStructureSettings>>,
    /// The project file's text `own` was computed from (`None`: no file).
    project_text: RwLock<Option<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum SettingsScope {
    Global,
    Project,
}

/// Settings a project's own file can't hold: the IDE's MCP server, imported color schemes, and
/// what agents may do without asking (commands run without asking, the modes new tasks start in,
/// whether new tasks ask for approvals).
const USER_ONLY: &[&[&str]] = &[
    &["mcpServer"],
    &["remoteDevelopment"],
    &["settingsSync"],
    &["editor", "customSchemes"],
    &["agentSecurity", "allowedCommands"],
    &["agents", "defaults"],
    &["agents", "newTaskApprovals"],
    &["agents", "observability"],
    &["agents", "resumeInterrupted"],
    &["agents", "confirmTerminateOnClose"],
    &["agents", "idleReleaseMinutes"],
    // OS notification centre: machine-local; projects must not enable/disable.
    &["notifications", "systemNotifications"],
    &["database", "globalSqlDialect"],
    // Web server auth and listener: a downloaded project must not set a known
    // password/token or widen the bind host of the machine's server.
    &["webServer"],
    // MDX JSX execution policy: projects must never opt themselves into automatic execution.
    &["languages", "markdown", "mdxExecution"],
    &["languages", "sdks"],
    &["languages", "java", "addedJdks"],
];

const PROJECT_ONLY: &[&[&str]] = &[&["languages", "java", "maven", "autoDiscover"]];

fn forbidden_settings(scope: SettingsScope) -> &'static [&'static [&'static str]] {
    match scope {
        SettingsScope::Global => PROJECT_ONLY,
        SettingsScope::Project => USER_ONLY,
    }
}

/// Rejects attempts to write secret-bearing OTLP header names (`Authorization`, `Cookie`,
/// `*token*`, `*secret*`, `*api-key*`, etc.) into plaintext `settings.toml`, whether via a
/// single map entry (`agents.observability.otlpHeaders.<Name>`) or a parent/whole-map update.
fn reject_sensitive_otlp_header_write(segments: &[&str], value: &Json) -> IdeResult<()> {
    if value.is_null() {
        return Ok(());
    }
    let reject = |name: &str| {
        if ide_core::settings::is_sensitive_otlp_header(name) {
            return Err(IdeError::invalid(format!(
                "refusing to store sensitive OTLP header `{name}` in plaintext settings"
            )));
        }
        Ok(())
    };
    let check_map = |v: &Json| -> IdeResult<()> {
        if let Some(map) = v.as_object() {
            for (k, val) in map {
                if !val.is_null() {
                    reject(k)?;
                }
            }
        }
        Ok(())
    };
    match segments {
        ["agents", "observability", "otlpHeaders", header_name] => reject(header_name),
        ["agents", "observability", "otlpHeaders"] => check_map(value),
        ["agents", "observability"] => value.get("otlpHeaders").map_or(Ok(()), check_map),
        ["agents"] => value.get("observability").and_then(|v| v.get("otlpHeaders")).map_or(Ok(()), check_map),
        _ => Ok(()),
    }
}

fn check_scope(scope: SettingsScope, key: &str, value: &Json) -> IdeResult<()> {
    let segments: Vec<&str> = key.split('.').collect();
    if let Some(path) = forbidden_settings(scope).iter().find(|path| match path.split_at_checked(segments.len()) {
        Some((head, rest)) => head == segments && rest.iter().try_fold(value, |v, seg| v.get(seg)).is_some(),
        None => segments.starts_with(path),
    }) {
        let owner = if scope == SettingsScope::Project { "user" } else { "project" };
        return Err(IdeError::invalid(format!("{} belongs to {owner} settings", path.join("."))));
    }
    Ok(())
}

/// Drop settings belonging to the other scope. A project's blocked agent commands
/// add to the ones below instead of replacing them.
fn restrict_layer(scope: SettingsScope, below: &Json, layer: &mut Json) {
    for &path in forbidden_settings(scope) {
        let (last, parents) = path.split_last().expect("non-empty path");
        if let Some(table) = parents.iter().try_fold(&mut *layer, |v, seg| v.get_mut(seg)).and_then(Json::as_object_mut)
        {
            table.remove(*last);
        }
    }
    if scope == SettingsScope::Global {
        return;
    }
    if let (Some(inherited), Some(blocked)) = (
        below.pointer("/agentSecurity/blockedCommands").and_then(Json::as_array),
        layer.pointer_mut("/agentSecurity/blockedCommands").and_then(Json::as_array_mut),
    ) {
        let mut all = inherited.clone();
        for pattern in blocked.drain(..) {
            if !all.contains(&pattern) {
                all.push(pattern);
            }
        }
        *blocked = all;
    }
    // Get from VCS › Subversion's repository locations are the user's, as IntelliJ's.
    if let Some(svn) = layer.get_mut("vcs").and_then(|v| v.get_mut("svn")).and_then(Json::as_object_mut) {
        svn.remove("checkoutUrls");
        svn.remove("typedUrls");
    }
    // The IDE-wide interpreter list, its view options and the project interpreters of
    // other projects belong to the user's settings, not to one project.
    if let Some(python) = layer.get_mut("languages").and_then(|l| l.get_mut("python")).and_then(Json::as_object_mut) {
        for key in [
            "interpreters",
            "hiddenInterpreters",
            "hideOtherProjectInterpreters",
            "showInterpreterPaths",
            "interpreterPaths",
        ] {
            python.remove(key);
        }
    }
}

fn defaults_json() -> Json {
    serde_json::to_value(Settings::default()).expect("settings serialize")
}

fn deep_merge(base: &mut Json, layer: &Json) {
    match (base, layer) {
        (Json::Object(base), Json::Object(layer)) => {
            for (k, v) in layer {
                match base.get_mut(k) {
                    Some(existing) => deep_merge(existing, v),
                    None => {
                        base.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (base, layer) => *base = layer.clone(),
    }
}

fn parse_layer(text: &str) -> Result<Json, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    serde_json::to_value(table).map_err(|e| e.to_string())
}

/// Older settings stored the navigation bar choice as a boolean (`showNavigationBar`,
/// `true` = enabled). Remap it into the three-state `navigationBar` before
/// deserialization, so a plain `navigationBar` field is all specta has to export.
fn normalize_navigation_bar(mut layer: Json) -> Json {
    let Some(appearance) = layer.get_mut("appearance").and_then(Json::as_object_mut) else {
        return layer;
    };
    if appearance.contains_key("navigationBar") {
        // Already migrated; leave invalid values for validation.
        return layer;
    }
    let Some(legacy) = appearance.remove("showNavigationBar") else {
        return layer;
    };
    if let Some(on) = legacy.as_bool() {
        appearance.insert("navigationBar".into(), Json::String(if on { "statusBar" } else { "hidden" }.into()));
    }
    // Not a boolean: leave it out and let the default apply, rather than silently
    // turning the navigation bar back on.
    layer
}

/// Reads one layer; `None` when missing or invalid (logged).
fn read_layer(file: &Path) -> Option<Json> {
    parse_layer_text(file, &read_layer_text(file)?)
}

/// The text of one layer; `None` when missing or unreadable (logged).
fn read_layer_text(file: &Path) -> Option<String> {
    match std::fs::read_to_string(file) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!("cannot read {}: {e}", file.display());
            None
        }
    }
}

/// Parses the `text` of the layer `file`; `None` when invalid (logged).
fn parse_layer_text(file: &Path, text: &str) -> Option<Json> {
    match parse_layer(text) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!("{} is not valid TOML, ignoring it: {e}", file.display());
            None
        }
    }
}

/// The first appearance theme key of `file` naming a removed theme, if any. Plugin themes
/// (`plugin:<id>/<theme>`) carry their plugin's id, so a plain id can only be a built-in's.
fn removed_theme_in(file: &Path) -> Option<String> {
    const KEYS: [&str; 3] = ["theme", "preferredLightTheme", "preferredDarkTheme"];
    let layer = read_layer(file)?;
    KEYS.iter()
        .filter_map(|key| match layer.pointer(&format!("/appearance/{key}"))? {
            Json::String(id) => Some(id.clone()),
            _ => None,
        })
        .find(|id| ide_core::settings::REMOVED_THEMES.iter().any(|(removed, _)| id.as_str() == *removed))
}

/// Merges `layer` onto `merged` if the result still deserializes, into the returned settings.
fn try_merge(merged: &mut Json, layer: Json) -> Result<Settings, String> {
    let (candidate, settings) = merged_onto(merged, &normalize_navigation_bar(layer))?;
    *merged = candidate;
    Ok(settings)
}

/// `layer` merged onto a copy of `below`, and its settings; an error when they don't deserialize.
fn merged_onto(below: &Json, layer: &Json) -> Result<(Json, Settings), String> {
    let mut candidate = below.clone();
    // Each named MCP server in a higher layer replaces a server of the same name in a lower layer as a whole.
    if let (Some(base_servers), Some(layer_servers)) = (
        candidate.pointer_mut("/agents/mcpServers").and_then(Json::as_object_mut),
        layer.pointer("/agents/mcpServers").and_then(Json::as_object),
    ) {
        for name in layer_servers.keys() {
            base_servers.remove(name);
        }
    }
    deep_merge(&mut candidate, layer);
    let settings = serde_json::from_value::<Settings>(candidate.clone()).map_err(|e| e.to_string())?;
    Ok((candidate, settings))
}

/// A value of a settings layer that doesn't deserialize: its key path and serde's message.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, specta::Type)]
pub struct InvalidSetting {
    /// Empty when the entire layer was ignored.
    pub path: Vec<String>,
    pub message: String,
}

#[derive(Clone, Debug, serde::Serialize, specta::Type)]
pub struct SettingsWarning {
    pub file: ide_core::IpcPath,
    pub scope: SettingsScope,
    pub invalid: Vec<InvalidSetting>,
}

/// The layer at `path` holding `value`, so probing a nested value merges onto the defaults like
/// the whole layer would.
fn nested_layer(path: &[String], value: Json) -> Json {
    path.iter().rev().fold(value, |inner, key| {
        let mut map = serde_json::Map::new();
        map.insert(key.clone(), inner);
        Json::Object(map)
    })
}

/// Appends every value in `node` that on its own makes the layer merged onto `below` fail.
/// A subtree that deserializes is skipped; one that doesn't is split until the offending keys.
fn find_invalid_values(below: &Json, node: &Json, path: &mut Vec<String>, out: &mut Vec<InvalidSetting>) {
    let Some(map) = node.as_object() else { return };
    for (key, value) in map {
        path.push(key.clone());
        if let Err(message) = merged_onto(below, &nested_layer(path, value.clone())) {
            // A table supplied for a scalar or array is itself wrong, regardless of its children.
            if value.is_object() && merged_onto(below, &nested_layer(path, Json::Object(Default::default()))).is_ok() {
                find_invalid_values(below, value, path, out);
            } else {
                out.push(InvalidSetting { path: path.clone(), message });
            }
        }
        path.pop();
    }
}

fn remove_nested(node: &mut Json, path: &[String]) {
    let Some((key, rest)) = path.split_first() else { return };
    let Some(map) = node.as_object_mut() else { return };
    if rest.is_empty() {
        map.remove(key);
        return;
    }
    let empty = match map.get_mut(key) {
        Some(child) => {
            remove_nested(child, rest);
            child.as_object().is_some_and(|m| m.is_empty())
        }
        None => false,
    };
    if empty {
        map.remove(key);
    }
}

/// Reuse the successful merge on the normal path. Only probe individual settings on failure.
/// If removing the identifiable bad values isn't sufficient, ignore the entire layer.
fn sanitize_layer(below: &Json, layer: Json) -> (Option<(Json, Settings)>, Vec<InvalidSetting>) {
    let mut layer = normalize_navigation_bar(layer);
    let mut invalid = Vec::new();
    let mut result = merged_onto(below, &layer);
    if result.is_err() {
        find_invalid_values(below, &layer, &mut Vec::new(), &mut invalid);
        if !invalid.is_empty() {
            for setting in &invalid {
                remove_nested(&mut layer, &setting.path);
            }
            result = merged_onto(below, &layer);
        }
    }
    match result {
        Ok(merged) => (Some(merged), invalid),
        Err(message) => {
            invalid.push(InvalidSetting { path: Vec::new(), message });
            (None, invalid)
        }
    }
}

fn warn_invalid(file: &Path, invalid: &[InvalidSetting]) {
    for setting in invalid {
        if setting.path.is_empty() {
            tracing::warn!("{} has invalid settings, ignoring it: {}", file.display(), setting.message);
        } else {
            tracing::warn!("{}: ignoring {}: {}", file.display(), setting.path.join("."), setting.message);
        }
    }
}

fn load_layer(
    file: &Path,
    scope: SettingsScope,
    below: &Json,
    mut layer: Json,
    warnings: &mut Vec<SettingsWarning>,
) -> Option<(Json, Settings)> {
    restrict_layer(scope, below, &mut layer);
    let (result, invalid) = sanitize_layer(below, layer);
    if !invalid.is_empty() {
        warn_invalid(file, &invalid);
        warnings.push(SettingsWarning { file: file.to_path_buf().into(), scope, invalid });
    }
    result
}

/// The defaults with the user settings file merged: the JSON the project layer merges onto, and
/// its settings when the merge happened (none for defaults alone).
type UserLayer = (Json, Option<Settings>);

fn user_layer(file: &Path, text: Option<&str>, warnings: &mut Vec<SettingsWarning>) -> UserLayer {
    let mut merged = defaults_json();
    let mut settings = None;
    if let Some(layer) = text.and_then(|text| parse_layer_text(file, text)) {
        let result = load_layer(file, SettingsScope::Global, &merged, layer, warnings);
        if let Some((candidate, s)) = result {
            merged = candidate;
            settings = Some(s);
        }
    }
    (merged, settings)
}

/// The effective settings of the project whose settings file is `project_file` (none: the user's
/// alone), merged onto `user`.
fn project_settings(
    user: std::borrow::Cow<'_, UserLayer>,
    project_file: Option<&Path>,
    text: Option<&str>,
    warnings: &mut Vec<SettingsWarning>,
) -> Settings {
    let below = &user.0;
    let layer = project_file.zip(text).and_then(|(file, text)| Some((file, parse_layer_text(file, text)?)));
    let merged = layer.and_then(|(file, layer)| load_layer(file, SettingsScope::Project, below, layer, warnings));
    let mut settings = match (merged, user) {
        (Some((_, settings)), _) => settings,
        (None, std::borrow::Cow::Owned((_, Some(settings)))) => settings,
        (None, std::borrow::Cow::Borrowed((_, Some(settings)))) => settings.clone(),
        (None, std::borrow::Cow::Owned((below, None))) => serde_json::from_value(below).unwrap_or_default(),
        (None, std::borrow::Cow::Borrowed((below, None))) => serde::Deserialize::deserialize(below).unwrap_or_default(),
    };
    if let Some(root) = project_file.and_then(Path::parent).and_then(Path::parent)
        && let Ok(Some(workspace)) = crate::workspace::Workspace::load(root)
        && workspace.is_container(root)
    {
        settings.general.project_name = workspace.name.clone();
        settings.project_structure.content_roots =
            workspace.projects.iter().map(|p| ide_core::ipc_path::to_ipc(p)).collect();
    }
    settings
}

/// `own` with the Project Structure plugins contribute added under it: a folder `own` marks keeps
/// its mark and one it unmarks stays unmarked, and its library or module of the same name wins.
fn with_contributions(mut own: Settings, contributions: &BTreeMap<String, ProjectStructureSettings>) -> Settings {
    if contributions.is_empty() {
        return own;
    }
    let ps = &mut own.project_structure;
    let unmarked: Vec<String> = ps.unmarked.iter().map(|p| crate::roots::normalize(p)).collect();
    let mut marked: std::collections::HashSet<String> =
        [&ps.source_roots, &ps.test_roots, &ps.resource_roots, &ps.test_resource_roots, &ps.excluded]
            .into_iter()
            .flatten()
            .map(|p| crate::roots::normalize(p))
            .collect();
    let mut add = |list: &mut Vec<String>, from: &[String]| {
        for path in from.iter().map(|p| crate::roots::normalize(p)) {
            if !unmarked.contains(&path) && marked.insert(path.clone()) {
                list.push(path);
            }
        }
    };
    for c in contributions.values() {
        add(&mut ps.source_roots, &c.source_roots);
        add(&mut ps.test_roots, &c.test_roots);
        add(&mut ps.resource_roots, &c.resource_roots);
        add(&mut ps.test_resource_roots, &c.test_resource_roots);
        add(&mut ps.excluded, &c.excluded);
        for library in &c.libraries {
            if !ps.libraries.iter().any(|l| l.name == library.name) {
                ps.libraries.push(library.clone());
            }
        }
        for (module, settings) in &c.modules {
            ps.modules.entry(module.clone()).or_insert_with(|| settings.clone());
        }
    }
    own
}

/// Reads the effective settings of several projects under the same user settings, as
/// [`SettingsStore::load`] each would: every read still reads the user file, but merges and
/// validates it again only when its text changed since the previous read.
pub struct ProjectSettingsReader {
    global_file: PathBuf,
    user: Option<(Option<String>, UserLayer)>,
}

impl ProjectSettingsReader {
    pub fn new(config_dir: &Path) -> Self {
        Self {
            global_file: config_dir.join(PROJECT_FILE),
            user: None,
        }
    }

    /// The effective settings of the project at `root`.
    pub fn effective(&mut self, root: &Path) -> Settings {
        let text = read_layer_text(&self.global_file);
        let user = match self.user.take() {
            Some((previous, user)) if previous == text => user,
            _ => user_layer(&self.global_file, text.as_deref(), &mut Vec::new()),
        };
        let project_file = project_dir::path(root, PROJECT_FILE);
        let project_text = read_layer_text(&project_file);
        let settings = project_settings(
            std::borrow::Cow::Borrowed(&user),
            Some(&project_file),
            project_text.as_deref(),
            &mut Vec::new(),
        );
        self.user = Some((text, user));
        settings
    }
}

fn json_to_toml(value: &Json) -> IdeResult<toml_edit::Value> {
    Ok(match value {
        Json::Null => return Err(IdeError::invalid("null is not allowed inside a settings value")),
        Json::Bool(b) => (*b).into(),
        Json::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64().ok_or_else(|| IdeError::invalid(format!("unsupported number {n}")))?.into(),
        },
        Json::String(s) => s.as_str().into(),
        Json::Array(items) => {
            let mut arr = toml_edit::Array::new();
            for item in items {
                arr.push(json_to_toml(item)?);
            }
            arr.into()
        }
        Json::Object(map) => {
            let mut t = toml_edit::InlineTable::new();
            // TOML has no null: an unset optional field is left out.
            for (k, v) in map.iter().filter(|(_, v)| !v.is_null()) {
                t.insert(k, json_to_toml(v)?);
            }
            t.into()
        }
    })
}

/// Sets (or removes, for `None`) a dotted key in a TOML document. A new
/// `map_entry` object becomes a `[languageServers.ruff]` table rather than an
/// inline table under an explicit `[languageServers]` header.
fn set_in_document(doc: &mut DocumentMut, segments: &[&str], value: Option<toml_edit::Value>, map_entry: bool) {
    let (last, parents) = segments.split_last().expect("non-empty key");
    let mut table: &mut dyn TableLike = doc.as_table_mut();
    let mut in_inline = false;
    for seg in parents {
        if !table.get(seg).is_some_and(Item::is_table_like) {
            if value.is_none() {
                return;
            }
            // Implicit: no `[languageServers]` header above `[languageServers.ruff]`.
            let mut new = Table::new();
            new.set_implicit(true);
            table.insert(seg, Item::Table(new));
        }
        let item = table.get_mut(seg).expect("table just ensured");
        in_inline |= item.is_inline_table();
        table = item.as_table_like_mut().expect("table just ensured");
    }
    match value {
        Some(toml_edit::Value::InlineTable(t))
            if map_entry && !in_inline && !matches!(table.get(last), Some(Item::Value(_))) =>
        {
            table.insert(last, Item::Table(t.into_table()));
        }
        Some(v) => match table.get_mut(last) {
            // Keep the key's decor (comments, spacing) when replacing a value.
            Some(Item::Value(existing)) => {
                let decor = existing.decor().clone();
                *existing = v;
                *existing.decor_mut() = decor;
            }
            _ => {
                table.insert(last, Item::Value(v));
            }
        },
        None => {
            table.remove(last);
        }
    }
}

impl SettingsStore {
    pub fn load(config_dir: &Path, project_root: Option<&Path>) -> Self {
        let store = Self {
            global_file: config_dir.join(PROJECT_FILE),
            project_file: project_root.map(|r| project_dir::path(r, PROJECT_FILE)),
            effective: RwLock::new(Settings::default()),
            warnings: RwLock::default(),
            own: RwLock::new(Settings::default()),
            contributions: RwLock::default(),
            project_text: RwLock::default(),
        };
        store.reload();
        store
    }

    /// The settings of the project at `root` under the same user settings.
    pub fn for_project(&self, root: &Path) -> Self {
        Self::load(self.global_file.parent().unwrap_or(Path::new("")), Some(root))
    }

    pub fn file(&self, scope: SettingsScope) -> Option<&Path> {
        match scope {
            SettingsScope::Global => Some(&self.global_file),
            SettingsScope::Project => self.project_file.as_deref(),
        }
    }

    fn layers(&self) -> Vec<(SettingsScope, PathBuf)> {
        [SettingsScope::Global, SettingsScope::Project]
            .into_iter()
            .filter_map(|scope| Some((scope, self.file(scope)?.to_path_buf())))
            .collect()
    }

    /// The removed built-in theme id (`REMOVED_THEMES`) a settings file still names, if any.
    /// `Settings` reports its stand-in, so this reads the files again: it is what a settings
    /// file named, not what the theme rows show now.
    pub fn named_removed_theme(&self) -> Option<String> {
        self.layers().into_iter().rev().find_map(|(_, file)| removed_theme_in(&file))
    }

    /// The settings of the user file and the project file's `text`, without the contributions,
    /// and the values they ignore.
    fn compute(&self, text: Option<&str>) -> (Settings, Vec<SettingsWarning>) {
        let mut warnings = Vec::new();
        let user = user_layer(&self.global_file, read_layer_text(&self.global_file).as_deref(), &mut warnings);
        let settings =
            project_settings(std::borrow::Cow::Owned(user), self.project_file.as_deref(), text, &mut warnings);
        (settings, warnings)
    }

    /// Makes `own`, computed from the project file's `text`, and the contributions merged under
    /// it the settings in effect: the effective ones.
    fn install(&self, text: Option<String>, own: Settings, warnings: Vec<SettingsWarning>) -> Settings {
        let contributions = self.contributions.read();
        let settings = with_contributions(own.clone(), &contributions);
        *self.warnings.write() = warnings;
        *self.own.write() = own;
        *self.effective.write() = settings.clone();
        *self.project_text.write() = text;
        settings
    }

    /// Values ignored in the most recent load, grouped by the file they came from.
    pub fn warnings(&self) -> Vec<SettingsWarning> {
        self.warnings.read().clone()
    }

    /// Reads the settings of other projects under the same user settings ([`Self::for_project`]).
    pub fn reader(&self) -> ProjectSettingsReader {
        ProjectSettingsReader::new(self.global_file.parent().unwrap_or(Path::new("")))
    }

    /// Effective (merged) settings.
    pub fn effective(&self) -> Settings {
        self.effective.read().clone()
    }

    /// Reads part of the effective settings without copying all of them.
    pub fn read_effective<T>(&self, read: impl FnOnce(&Settings) -> T) -> T {
        read(&self.effective.read())
    }

    /// Settings defined in `scope`'s file alone (without merging the other layer).
    pub fn layer(&self, scope: SettingsScope) -> Settings {
        if let Some(file) = self.file(scope)
            && let Some(mut layer) = read_layer(file)
        {
            let below = defaults_json();
            restrict_layer(scope, &below, &mut layer);
            let (result, invalid) = sanitize_layer(&below, layer);
            warn_invalid(file, &invalid);
            if let Some((_, settings)) = result {
                return settings;
            }
        }
        Settings::default()
    }

    /// Sets one dotted key, e.g. `editor.fontSize`, to a JSON value in `scope`.
    /// `null` removes the key from that layer. Unknown keys and values of the
    /// wrong type are rejected with `InvalidInput`; the file is left untouched.
    pub fn set(&self, scope: SettingsScope, key: &str, value: serde_json::Value) -> IdeResult<Settings> {
        check_scope(scope, key, &value)?;
        self.set_segments(scope, key, &key.split('.').collect::<Vec<_>>(), value)
    }

    /// Sets (`null`: removes) the `entry` of the map setting `map`, e.g. `editor.encodings.mappings`.
    /// Unlike a dotted key of [`set`](Self::set), `entry` may hold dots: a file path.
    pub fn set_map_entry(
        &self,
        scope: SettingsScope,
        map: &str,
        entry: &str,
        value: serde_json::Value,
    ) -> IdeResult<Settings> {
        check_scope(scope, map, &serde_json::json!({ entry: value }))?;
        let segments: Vec<&str> = map.split('.').chain([entry]).collect();
        self.set_segments(scope, &format!("{map}.{entry}"), &segments, value)
    }

    fn set_segments(
        &self,
        scope: SettingsScope,
        key: &str,
        segments: &[&str],
        value: serde_json::Value,
    ) -> IdeResult<Settings> {
        let file = self.file(scope).ok_or_else(|| IdeError::invalid("no project is open"))?.to_path_buf();
        if segments.iter().any(|s| s.is_empty()) {
            return Err(IdeError::invalid(format!("invalid settings key {key:?}")));
        }
        reject_sensitive_otlp_header_write(segments, &value)?;
        let defaults = defaults_json();
        let mut cursor = &defaults;
        let mut map_entry = false;
        for (i, seg) in segments.iter().enumerate() {
            match cursor.get(seg) {
                Some(next) => cursor = next,
                // An entry of a map setting (`languageServers.rust-analyzer`): the merge below validates it.
                None if cursor.as_object().is_some_and(|m| m.is_empty()) => {
                    map_entry = i + 1 == segments.len();
                    break;
                }
                None => return Err(IdeError::invalid(format!("unknown setting {key:?}"))),
            }
        }

        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let mut doc: DocumentMut = text
            .parse()
            .map_err(|e| IdeError::invalid(format!("{} is not valid TOML; fix it first: {e}", file.display())))?;
        let new_value = if value.is_null() { None } else { Some(json_to_toml(&value)?) };
        set_in_document(&mut doc, segments, new_value, map_entry);
        let new_text = doc.to_string();

        // Validate the resulting stack before touching the disk. Values already invalid in a
        // layer are dropped as reads drop them; the key being written must hold.
        let mut merged = defaults;
        for (layer_scope, layer_file) in self.layers() {
            let is_target = layer_scope == scope;
            let mut layer = if is_target {
                parse_layer(&new_text).map_err(|e| IdeError::invalid(format!("invalid value for {key}: {e}")))?
            } else if let Some(layer) = read_layer(&layer_file) {
                layer
            } else {
                continue;
            };
            restrict_layer(layer_scope, &merged, &mut layer);
            let (result, invalid) = sanitize_layer(&merged, layer);
            if is_target {
                // Match by segment (map entries may contain dots), including a rejected parent
                // or child of the written value. An empty path means the whole layer failed.
                if let Some(setting) = invalid.iter().find(|s| s.path.iter().zip(segments).all(|(a, b)| a == b)) {
                    return Err(IdeError::invalid(format!("invalid value for {key}: {}", setting.message)));
                }
                break;
            }
            if let Some((candidate, _)) = result {
                merged = candidate;
            }
        }

        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        ide_vfs::write_atomic(&file, new_text.as_bytes())?;
        Ok(self.reload())
    }

    /// The global settings file as JSON, as written (no defaults); empty when there is none.
    pub fn global_layer(&self) -> IdeResult<Json> {
        match std::fs::read_to_string(&self.global_file) {
            Ok(text) => parse_layer(&text).map_err(|e| {
                IdeError::invalid(format!("{} is not valid TOML; fix it first: {e}", self.global_file.display()))
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Json::Object(Default::default())),
            Err(e) => Err(e.into()),
        }
    }

    /// Sets (`Some`) or removes (`None`) several global settings, by key segments, in one write
    /// that keeps the file's comments; rejected as a whole if the result does not deserialize.
    /// `write: false` only checks that.
    pub fn apply_global_changes(&self, changes: &[(Vec<String>, Option<Json>)], write: bool) -> IdeResult<()> {
        let text = match std::fs::read_to_string(&self.global_file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let mut doc: DocumentMut = text.parse().map_err(|e| {
            IdeError::invalid(format!("{} is not valid TOML; fix it first: {e}", self.global_file.display()))
        })?;
        for (segments, value) in changes {
            let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
            if segments.is_empty() {
                continue;
            }
            if let Some(v) = value {
                reject_sensitive_otlp_header_write(&segments, v)?;
            }
            let value = value.as_ref().filter(|v| !v.is_null()).map(json_to_toml).transpose()?;
            set_in_document(&mut doc, &segments, value, true);
        }
        let text = doc.to_string();
        let mut merged = defaults_json();
        let layer = parse_layer(&text).map_err(|e| IdeError::invalid(format!("invalid settings: {e}")))?;
        try_merge(&mut merged, layer).map_err(|e| IdeError::invalid(format!("invalid settings: {e}")))?;
        if write {
            if let Some(dir) = self.global_file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            ide_vfs::write_atomic(&self.global_file, text.as_bytes())?;
            self.reload();
        }
        Ok(())
    }

    /// Re-reads all layers from disk.
    pub fn reload(&self) -> Settings {
        let text = self.project_file.as_deref().and_then(read_layer_text);
        let (own, warnings) = self.compute(text.as_deref());
        self.install(text, own, warnings)
    }

    /// Re-reads the project file after it changed on disk, outside [`set`](Self::set): the
    /// effective settings before and after, the plugins' contributions still merged under the
    /// file's own. `None` when its text is the one they already hold (this store's own write, or
    /// a touch). A value of the wrong type is ignored as on [`load`](Self::load); a file that isn't
    /// valid TOML, or is ignored as a whole, keeps the previous settings in effect and is the error.
    pub fn reload_project_file(&self) -> Result<Option<(Settings, Settings)>, String> {
        let Some(file) = self.project_file.as_deref() else { return Ok(None) };
        let text = read_layer_text(file);
        if *self.project_text.read() == text {
            return Ok(None);
        }
        if let Some(text) = &text {
            parse_layer(text).map_err(|e| format!("{} is not valid TOML, ignoring it: {e}", file.display()))?;
        }
        let (own, warnings) = self.compute(text.as_deref());
        let ignored = warnings.iter().filter(|w| w.scope == SettingsScope::Project).flat_map(|w| &w.invalid);
        if let Some(whole) = ignored.into_iter().find(|i| i.path.is_empty()) {
            return Err(format!("{} has invalid settings, ignoring it: {}", file.display(), whole.message));
        }
        let before = self.effective();
        Ok(Some((before, self.install(text, own, warnings))))
    }

    /// The effective settings without what plugins contribute: what the Settings dialog shows,
    /// so that the contributions are never written to a settings file.
    pub fn own(&self) -> Settings {
        self.own.read().clone()
    }

    /// Replaces the Project Structure `owner` (a plugin) contributes; an empty one removes it.
    /// Whether the effective settings changed.
    pub fn set_contribution(&self, owner: &str, structure: ProjectStructureSettings) -> bool {
        let mut contributions = self.contributions.write();
        let previous = if structure == ProjectStructureSettings::default() {
            contributions.remove(owner)
        } else {
            contributions.insert(owner.to_owned(), structure.clone())
        };
        if previous.unwrap_or_default() == structure {
            return false;
        }
        let settings = with_contributions(self.own.read().clone(), &contributions);
        let mut effective = self.effective.write();
        let changed = *effective != settings;
        *effective = settings;
        changed
    }

    /// The folders plugins contribute, as roots detected from `plugin:<id>`.
    pub fn contributed_roots(&self) -> Vec<crate::roots::SourceFolder> {
        use crate::roots::{RootKind, SourceFolder, normalize};
        let mut out = Vec::new();
        for (owner, c) in self.contributions.read().iter() {
            for (list, kind) in [
                (&c.source_roots, RootKind::Source),
                (&c.test_roots, RootKind::Test),
                (&c.resource_roots, RootKind::Resources),
                (&c.test_resource_roots, RootKind::TestResources),
                (&c.excluded, RootKind::Excluded),
            ] {
                out.extend(list.iter().map(|path| SourceFolder {
                    path: normalize(path),
                    kind,
                    detected_from: Some(format!("plugin:{owner}")),
                }));
            }
        }
        out
    }

    /// The plugins contributing Project Structure.
    pub fn contributors(&self) -> Vec<String> {
        self.contributions.read().keys().cloned().collect()
    }

    /// File › Manage IDE Settings › Export Settings…: the global layer plus
    /// frontend-held IDE state (`storage`: keymaps' companions such as live
    /// templates, macros) as one JSON file.
    pub fn export_bundle(&self, path: &Path, storage: BTreeMap<String, String>) -> IdeResult<()> {
        let settings = match std::fs::read_to_string(&self.global_file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let bundle = SettingsBundle { format: BUNDLE_FORMAT.into(), version: BUNDLE_VERSION, settings, storage };
        let json = serde_json::to_vec_pretty(&bundle).map_err(|e| IdeError::internal(e.to_string()))?;
        ide_vfs::write_atomic(path, &json)?;
        Ok(())
    }

    /// Import Settings…: replaces the global layer with the bundle's (validated
    /// first) and returns the new effective settings and the bundle's `storage`.
    pub fn import_bundle(&self, path: &Path) -> IdeResult<(Settings, BTreeMap<String, String>)> {
        let bytes = std::fs::read(path)?;
        let bundle: SettingsBundle = serde_json::from_slice(&bytes)
            .map_err(|e| IdeError::invalid(format!("not an Rebasing settings file: {e}")))?;
        if bundle.format != BUNDLE_FORMAT || bundle.version > BUNDLE_VERSION {
            return Err(IdeError::invalid("not an Rebasing settings file, or one from a newer version"));
        }
        let layer = parse_layer(&bundle.settings).map_err(|e| IdeError::invalid(format!("invalid settings: {e}")))?;
        reject_sensitive_otlp_header_write(&["agents"], layer.get("agents").unwrap_or(&Json::Null))?;
        try_merge(&mut defaults_json(), layer).map_err(|e| IdeError::invalid(format!("invalid settings: {e}")))?;
        if let Some(dir) = self.global_file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        ide_vfs::write_atomic(&self.global_file, bundle.settings.as_bytes())?;
        Ok((self.reload(), bundle.storage))
    }
}

/// A JetBrains IDE's settings folder or exported archive: every
/// entry name, and the text of the entries Rebasing maps (the frontend does the mapping).
#[derive(serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct JetBrainsSettings {
    pub entries: Vec<String>,
    /// Entry name → text, for the files Rebasing reads: `colors/*.icls`, `keymaps/*.xml`,
    /// `codestyles/*.xml`, `templates/*.xml`, `inspection/*.xml`, some of `options/`, and the plugin lists
    /// `installed.txt` and `disabled_plugins.txt` (plugin ids, one per line).
    pub files: BTreeMap<String, String>,
}

const JETBRAINS_MARKER: &str = "IntelliJ IDEA Global Settings";
const JETBRAINS_OPTIONS: [&str; 15] = [
    "options/editor-font.xml",
    "options/terminal-font.xml",
    "options/colors.scheme.xml",
    "options/code.style.schemes.xml",
    "options/editor.xml",
    "options/ide.general.xml",
    // The active keymap is stored per operating system.
    "options/mac/keymap.xml",
    "options/windows/keymap.xml",
    "options/linux/keymap.xml",
    // JDKs, and the build tool settings for new projects.
    "options/jdk.table.xml",
    "options/project.default.xml",
    "options/gradle.default.xml",
    "options/gradle.settings.xml",
    // DataGrip (and every IDE with the Database tool): the data sources the
    // import maps onto Rebasing's own.
    "options/dataSources.xml",
    "options/dataSources.local.xml",
];
/// Options files whose paths use `$USER_HOME$`, replaced by this machine's home folder when read.
const JETBRAINS_HOME_PATHS: [&str; 4] = [
    "options/jdk.table.xml",
    "options/project.default.xml",
    "options/gradle.default.xml",
    "options/gradle.settings.xml",
];
/// Folders whose files are all read: (folder, extension).
const JETBRAINS_READ_DIRS: [(&str, &str); 5] = [
    ("colors/", ".icls"),
    ("keymaps/", ".xml"),
    ("codestyles/", ".xml"),
    ("templates/", ".xml"),
    ("inspection/", ".xml"),
];
const JETBRAINS_MAX_TEXT: u64 = 4 << 20;

/// The settings of a JetBrains IDE: an exported `settings.zip`, or the IDE's own settings folder
/// (`options/`, `colors/`, … as an installed IDE keeps them).
pub fn read_jetbrains_settings(path: &Path) -> IdeResult<JetBrainsSettings> {
    let mut settings = if path.is_dir() { read_jetbrains_folder(path) } else { read_jetbrains_archive(path) }?;
    if let Some(home) = std::env::home_dir() {
        expand_user_home(&mut settings.files, &home.to_string_lossy());
    }
    Ok(settings)
}

fn expand_user_home(files: &mut BTreeMap<String, String>, home: &str) {
    let home = home.trim_end_matches(['/', '\\']);
    for name in JETBRAINS_HOME_PATHS {
        if let Some(text) = files.get_mut(name) {
            *text = text.replace("$USER_HOME$", home);
        }
    }
}

/// Plugin ids, one per line: installed from the marketplace (an export writes it), and disabled.
const JETBRAINS_PLUGIN_LISTS: [&str; 2] = ["installed.txt", "disabled_plugins.txt"];
/// Plugin folders scanned for ids in a settings folder.
const JETBRAINS_MAX_PLUGINS: usize = 500;

fn is_mapped_jetbrains_file(name: &str) -> bool {
    JETBRAINS_OPTIONS.contains(&name)
        || JETBRAINS_PLUGIN_LISTS.contains(&name)
        || JETBRAINS_READ_DIRS
            .iter()
            .any(|(dir, ext)| name.strip_prefix(dir).is_some_and(|n| !n.contains('/') && n.ends_with(ext)))
}

/// Folders of the settings folder whose files are listed (their names say what the user customised).
const JETBRAINS_LISTED_DIRS: [&str; 9] = [
    "options",
    "options/mac",
    "options/windows",
    "options/linux",
    "colors",
    "keymaps",
    "codestyles",
    "templates",
    "inspection",
];

fn read_jetbrains_folder(dir: &Path) -> IdeResult<JetBrainsSettings> {
    use std::io::Read;
    let real_dir = |path: &Path| path.symlink_metadata().is_ok_and(|m| m.is_dir());
    if !real_dir(dir) || !real_dir(&dir.join("options")) {
        return Err(IdeError::invalid("not a JetBrains settings folder"));
    }
    let mut entries = Vec::new();
    let mut files = BTreeMap::new();
    for sub in JETBRAINS_LISTED_DIRS {
        if !real_dir(&dir.join(sub)) {
            continue;
        }
        let mut names: Vec<String> = std::fs::read_dir(dir.join(sub))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for file in names {
            let name = format!("{sub}/{file}");
            if is_mapped_jetbrains_file(&name) {
                let mut text = String::new();
                std::fs::File::open(dir.join(sub).join(&file))?
                    .take(JETBRAINS_MAX_TEXT)
                    .read_to_string(&mut text)
                    .map_err(|e| IdeError::invalid(format!("{name}: {e}")))?;
                files.insert(name.clone(), text);
            }
            entries.push(name);
        }
    }
    let disabled = dir.join("disabled_plugins.txt");
    if disabled.symlink_metadata().is_ok_and(|m| m.is_file()) {
        let mut text = String::new();
        std::fs::File::open(&disabled)?.take(JETBRAINS_MAX_TEXT).read_to_string(&mut text).ok();
        files.insert("disabled_plugins.txt".into(), text);
        entries.push("disabled_plugins.txt".into());
    }
    // An exported archive lists the plugins in `installed.txt`; here they sit in a folder.
    let plugins = jetbrains_plugins_dir(dir, cfg!(not(any(target_os = "macos", windows))), |key| std::env::var_os(key));
    if real_dir(&plugins) {
        let ids = installed_plugin_ids(&plugins);
        if !ids.is_empty() {
            files.insert("installed.txt".into(), ids.join("\n"));
            entries.push("installed.txt".into());
        }
    }
    Ok(JetBrainsSettings { entries, files })
}

/// Where the IDE of settings folder `config` keeps its plugins: its `plugins/`, except under the XDG
/// layout (Linux), where `$XDG_CONFIG_HOME/<vendor>/<IDE>` keeps them in `$XDG_DATA_HOME/<vendor>/<IDE>`.
fn jetbrains_plugins_dir(config: &Path, xdg: bool, env: impl Fn(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    let own = config.join("plugins");
    if !xdg || own.is_dir() {
        return own;
    }
    let var = |key: &str| env(key).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = var("HOME");
    let config_root = var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
    let data_root = var("XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local").join("share")));
    let (Some(vendor), Some(name), Some(config_root), Some(data_root)) =
        (config.parent(), config.file_name(), config_root, data_root)
    else {
        return own;
    };
    match vendor.file_name() {
        Some(vendor_name) if vendor.parent() == Some(config_root.as_path()) => data_root.join(vendor_name).join(name),
        _ => own,
    }
}

/// Ids of the plugins in a plugins folder: each is a jar there, or a folder whose `lib/*.jar`
/// holds `META-INF/plugin.xml`. Links are not followed.
fn installed_plugin_ids(plugins: &Path) -> Vec<String> {
    let files = |dir: &Path| -> Vec<std::path::PathBuf> {
        let mut jars: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "jar"))
            .collect();
        jars.sort();
        jars
    };
    let mut ids: Vec<String> = std::fs::read_dir(plugins)
        .into_iter()
        .flatten()
        .flatten()
        .take(JETBRAINS_MAX_PLUGINS)
        .filter_map(|entry| {
            let kind = entry.file_type().ok()?;
            let lib = entry.path().join("lib");
            let jars = if kind.is_dir() && lib.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                files(&lib)
            } else if kind.is_file() && entry.path().extension().is_some_and(|x| x == "jar") {
                vec![entry.path()]
            } else {
                return None;
            };
            jars.iter().find_map(|jar| plugin_id(jar))
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// `<id>` of the jar's `META-INF/plugin.xml` (`<name>` when it has none, as IDEA does).
fn plugin_id(jar: &Path) -> Option<String> {
    use std::io::Read;
    let mut archive = zip::ZipArchive::new(std::fs::File::open(jar).ok()?).ok()?;
    let mut text = String::new();
    archive.by_name("META-INF/plugin.xml").ok()?.take(JETBRAINS_MAX_TEXT).read_to_string(&mut text).ok()?;
    while let Some(start) = text.find("<!--") {
        let end = text[start..].find("-->").map_or(text.len(), |e| start + e + 3);
        text.replace_range(start..end, "");
    }
    let tag = |name: &str| {
        let start = text.find(&format!("<{name}>"))? + name.len() + 2;
        let end = text[start..].find(&format!("</{name}>"))? + start;
        Some(text[start..end].trim().to_owned()).filter(|s| !s.is_empty() && !s.contains('\n'))
    };
    tag("id").or_else(|| tag("name"))
}

fn read_jetbrains_archive(path: &Path) -> IdeResult<JetBrainsSettings> {
    use std::io::Read;
    let not_jetbrains = || IdeError::invalid("not a JetBrains settings archive");
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path)?).map_err(|_| not_jetbrains())?;
    let mut entries = Vec::with_capacity(archive.len());
    let mut files = BTreeMap::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|_| not_jetbrains())?;
        let name = entry.name().map_err(|_| not_jetbrains())?.into_owned();
        if is_mapped_jetbrains_file(&name) {
            let mut text = String::new();
            entry
                .take(JETBRAINS_MAX_TEXT)
                .read_to_string(&mut text)
                .map_err(|e| IdeError::invalid(format!("{name}: {e}")))?;
            files.insert(name.clone(), text);
        }
        entries.push(name);
    }
    if !entries.iter().any(|e| e == JETBRAINS_MARKER) {
        return Err(not_jetbrains());
    }
    Ok(JetBrainsSettings { entries, files })
}

const BUNDLE_FORMAT: &str = "openidea-settings";
const BUNDLE_VERSION: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
struct SettingsBundle {
    format: String,
    version: u32,
    /// The global `settings.toml`, verbatim (comments included).
    settings: String,
    #[serde(default)]
    storage: BTreeMap<String, String>,
}

