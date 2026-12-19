use gtk::gio::{self, prelude::*};
use std::path::PathBuf;

const WM_SCHEMA: &str = "org.gnome.desktop.wm.preferences";
const CLASSIC_SCHEMA: &str = "org.gnome.shell.extensions.classic-overrides";
const KEY: &str = "button-layout";

pub(super) fn read(gtk_layout: Option<String>, wayland: bool) -> Option<String> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let appimage = std::env::var_os("APPDIR").is_some_and(|dir| !dir.is_empty());
    if !uses_host_schema(wayland, appimage, &desktop) {
        return gtk_layout;
    }
    let current = gio::SettingsSchemaSource::default().and_then(|source| layout_from_source(&source, &desktop, None));
    if !matches_schema_layout(gtk_layout.as_deref(), current.as_deref()) {
        return gtk_layout;
    }
    host_source()
        .and_then(|source| layout_from_source(&source, &desktop, None))
        .filter(|layout| ide_core::platform::WindowButtonLayout::from_gtk_decoration_layout(layout).is_some())
        .or(gtk_layout)
}

fn matches_schema_layout(gtk_layout: Option<&str>, schema_layout: Option<&str>) -> bool {
    use ide_core::platform::WindowButtonLayout;
    gtk_layout
        .and_then(WindowButtonLayout::from_gtk_decoration_layout)
        .zip(schema_layout.and_then(WindowButtonLayout::from_gtk_decoration_layout))
        .is_some_and(|(gtk, schema)| gtk == schema)
}

fn uses_host_schema(wayland: bool, appimage: bool, desktop: &str) -> bool {
    wayland
        && appimage
        && desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("GNOME") || name.eq_ignore_ascii_case("GNOME-Classic"))
}

fn host_source() -> Option<gio::SettingsSchemaSource> {
    use ide_core::process::host_var_os;
    let mut dirs = Vec::new();
    if let Some(schema_dirs) = host_var_os("GSETTINGS_SCHEMA_DIR") {
        dirs.extend(std::env::split_paths(&schema_dirs));
    }
    let data_home = host_var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()).map(PathBuf::from).or_else(|| {
        host_var_os("HOME").filter(|value| !value.is_empty()).map(|home| PathBuf::from(home).join(".local/share"))
    });
    if let Some(home) = data_home {
        dirs.push(home.join("glib-2.0/schemas"));
    }
    let data_dirs = host_var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(std::env::split_paths(&data_dirs).map(|dir| dir.join("glib-2.0/schemas")));
    schema_source(dirs)
}

fn schema_source(dirs: Vec<PathBuf>) -> Option<gio::SettingsSchemaSource> {
    // Do not inherit GLib's default source: AppImages prepend their own desktop schemas.
    dirs.into_iter().rev().fold(None, |parent, dir| {
        gio::SettingsSchemaSource::from_directory(dir, parent.as_ref(), false).ok().or(parent)
    })
}

fn layout_from_source(
    source: &gio::SettingsSchemaSource,
    desktop: &str,
    backend: Option<&gio::SettingsBackend>,
) -> Option<String> {
    let classic = desktop.split(':').any(|name| name.eq_ignore_ascii_case("GNOME-Classic"));
    let schema =
        classic.then(|| source.lookup(CLASSIC_SCHEMA, true)).flatten().or_else(|| source.lookup(WM_SCHEMA, true))?;
    if !schema.has_key(KEY) || schema.path().is_none() {
        return None;
    }
    let settings = gio::Settings::new_full(&schema, backend, None);
    settings.value(KEY).str().map(str::to_owned)
}

