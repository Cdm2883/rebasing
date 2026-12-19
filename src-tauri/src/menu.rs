//! Native application menu.
//!
//! The menu is described by a pure spec table ([`spec`]) and rendered with
//! Tauri's menu API ([`build`]). IDE items carry their *action id* as the menu
//! item id; clicking one emits [`MENU_EVENT`] to the focused window, whose
//! frontend runs `executeAction(id)`.
//!
//! # Accelerators
//! The JS keymap is the only dispatcher of IDE shortcuts (`when` clauses, chords,
//! user overrides). On macOS a focused WKWebView receives every key event before
//! the menu, and the menu performs a key equivalent only when the page did not
//! handle the key. IDE items therefore carry the native accelerator of their first
//! keymap binding ([`MenuConfig::accelerators`]) so the menu draws the shortcut in
//! its own column, and a menu event that such a key equivalent fires is dropped
//! ([`fires_natively`]): the keymap has already declined that key. Bindings with no
//! native form (chords, double modifiers) show no shortcut, as in IDEA. Items with
//! a spec accelerator fire natively for keys the keymap never binds: Quit and
//! window cycling, next to the macOS clipboard/undo roles that text inputs need.

pub use ide_host::menu::*;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, MenuItemKind, NativeIcon, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Runtime};

/// Event emitted to the focused window when an IDE menu item is clicked.
pub const MENU_EVENT: &str = "openidea://menu";

/// Payload of [`MENU_EVENT`]: the route, and the window that was in front when the item was
/// chosen if the action runs in another one (a Settings window's project window).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuEvent<'a> {
    #[serde(flatten)]
    pub route: &'a MenuRoute,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_to: Option<&'a str>,
}

fn render_dynamic(item: &DynamicItem, config: &MenuConfig) -> RenderedItem {
    RenderedItem::Action {
        id: item.item_id(),
        text: item.label.clone(),
        accel: config.dynamic_accelerator(item).map(Into::into),
        checked: item.checked,
    }
}

#[derive(Default)]
pub struct MenuState {
    pub config: Mutex<MenuConfig>,
    /// Action ids the focused window cannot run now, derived from `disabled_by_window` and menu routing.
    pub disabled: Mutex<HashSet<String>>,
    /// Action ids each window reports as disabled (no context / not registered), cached per window.
    pub disabled_by_window: Mutex<HashMap<String, HashSet<String>>>,
    /// Visible menu last installed. Accelerators of actions that are not on the menu
    /// are not part of this, so they must not redraw the macOS menu bar.
    rendered: Mutex<Option<Vec<RenderedMenu>>>,
    /// The Remote Development projects of the frontend's recent list.
    pub remote_recent: Mutex<Vec<RemoteRecent>>,
}

/// Stores the remote recent list; `false` when it is unchanged.
pub fn store_remote_recent(state: &MenuState, next: Vec<RemoteRecent>) -> bool {
    let mut current = state.remote_recent.lock();
    if *current == next {
        return false;
    }
    *current = next;
    true
}

/// Stores `next` when it differs from the config last used to build the menu.
/// Callers must not replace the menu on `false`: `set_menu` redraws the macOS menu bar.
pub fn store_config(state: &MenuState, next: MenuConfig) -> bool {
    let mut current = state.config.lock();
    if *current == next {
        return false;
    }
    *current = next;
    true
}

/// Whether the item `id` performs its own key equivalent: only items with a spec accelerator.
/// A keymap accelerator is drawn for display, and its key reached the menu because the
/// keymap declined it, so an event it fires is dropped.
#[cfg(any(target_os = "macos", test))]
pub fn fires_natively(spec: &[Entry], id: &str) -> bool {
    spec.iter().any(|entry| match entry {
        Entry::Submenu { children, .. } => fires_natively(children, id),
        Entry::Action { id: action, accel, .. } => *action == id && accel.is_some(),
        _ => false,
    })
}

/// The action an item id stands for, if it is an IDE action item.
fn item_action(id: &str) -> Option<&str> {
    if id.starts_with(RECENT_PREFIX) || is_recent_placeholder(id) || id.starts_with("submenu:") {
        return None;
    }
    Some(id.strip_prefix(DYNAMIC_PREFIX).map_or(id, |rest| rest.split_once('|').map_or(rest, |(a, _)| a)))
}

/// Whether the item `id` is enabled given the disabled action ids.
pub fn item_enabled(id: &str, disabled: &HashSet<String>) -> bool {
    !is_recent_placeholder(id) && item_action(id).is_none_or(|a| !disabled.contains(a))
}

/// Updates the enabled state of the installed menu's items in place (no rebuild).
pub fn apply_disabled<R: Runtime>(app: &AppHandle<R>, disabled: &HashSet<String>) {
    fn walk<R: Runtime>(items: Vec<MenuItemKind<R>>, disabled: &HashSet<String>) {
        for item in items {
            match item {
                MenuItemKind::MenuItem(i) => {
                    let enabled = item_enabled(i.id().as_ref(), disabled);
                    if i.is_enabled().is_ok_and(|e| e != enabled) {
                        let _ = i.set_enabled(enabled);
                    }
                }
                MenuItemKind::Check(i) => {
                    let enabled = item_enabled(i.id().as_ref(), disabled);
                    if i.is_enabled().is_ok_and(|e| e != enabled) {
                        let _ = i.set_enabled(enabled);
                    }
                }
                MenuItemKind::Submenu(s) => {
                    if let Ok(children) = s.items() {
                        walk(children, disabled)
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(menu) = app.menu()
        && let Ok(items) = menu.items()
    {
        walk(items, disabled);
    }
}

/// One top-level menu, as it will actually be drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RenderedMenu {
    id: &'static str,
    title: String,
    items: Vec<RenderedItem>,
}

/// A visible menu row. Unused keymap accelerators are intentionally absent.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RenderedItem {
    Submenu {
        id: String,
        title: String,
        current: bool,
        items: Vec<RenderedItem>,
    },
    /// `accel` is the spec's accelerator, or else the keymap's from [`MenuConfig::accelerators`].
    /// `checked` is set for a toggle, drawn as a check item.
    Action {
        id: String,
        text: String,
        accel: Option<String>,
        checked: Option<bool>,
    },
    /// Always disabled (`No Recent Projects`).
    Placeholder {
        id: String,
        text: String,
    },
    Native {
        kind: Native,
        text: String,
    },
    Separator,
}

fn prepared_spec<R: Runtime>(app: &AppHandle<R>, os: Os) -> Vec<Entry> {
    let mut entries = spec(os);
    if !crate::commands::window::updates_configured(app) {
        entries = without_action(entries, "app.checkForUpdates");
    }
    entries
}

/// Visible items for `entries`. Accelerators that no item displays do not affect the result.
fn render_bar(entries: &[Entry], config: &MenuConfig, recent: &[RecentItem]) -> Vec<RenderedMenu> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Submenu { id, label, children } => {
                Some(RenderedMenu { id, title: config.label(id, label), items: render_items(children, config, recent) })
            }
            _ => None,
        })
        .collect()
}

fn render_items(entries: &[Entry], config: &MenuConfig, recent: &[RecentItem]) -> Vec<RenderedItem> {
    let mut out = Vec::new();
    for entry in entries {
        match entry {
            Entry::Submenu { id, label, children } => out.push(RenderedItem::Submenu {
                id: (*id).into(),
                title: config.label(id, label),
                current: false,
                items: render_items(children, config, recent),
            }),
            Entry::Action { id, label, accel, hint, check } => out.push(RenderedItem::Action {
                id: (*id).into(),
                text: config.item_text(id, label, *hint),
                accel: accel.or_else(|| config.accelerator(id)).map(Into::into),
                checked: check.then(|| config.checked.iter().any(|c| c == id)),
            }),
            Entry::Dynamic(DYNAMIC_LAYOUTS) => {
                let layouts = config.layout_menus();
                if !layouts.is_empty() {
                    out.push(RenderedItem::Separator);
                }
                out.extend(layouts.into_iter().map(|layout| {
                    RenderedItem::Submenu {
                        id: layout.id,
                        title: layout.name.replace('&', "&&"),
                        current: layout.current,
                        items: layout
                            .items
                            .into_iter()
                            .map(|item| item.map_or(RenderedItem::Separator, |item| render_dynamic(&item, config)))
                            .collect(),
                    }
                }));
            }
            Entry::Dynamic(DYNAMIC_PLUGIN_TOOLS) => {
                out.extend(config.plugin_tools().map(|(item, children)| {
                    if children.is_empty() {
                        render_dynamic(item, config)
                    } else {
                        RenderedItem::Submenu {
                            id: item.item_id(),
                            title: item.label.replace('&', "&&"),
                            current: false,
                            items: children.iter().map(|child| render_dynamic(child, config)).collect(),
                        }
                    }
                }));
            }
            Entry::Dynamic(slot) if let Some((id, label)) = dynamic_submenu(slot) => {
                let items = config.dynamic_items(slot);
                if !items.is_empty() {
                    out.push(RenderedItem::Submenu {
                        id: id.into(),
                        title: config.label(id, label),
                        current: false,
                        items: items.iter().map(|item| render_dynamic(item, config)).collect(),
                    });
                    out.push(RenderedItem::Separator);
                }
            }
            Entry::Dynamic(slot) => {
                out.extend(config.dynamic_items(slot).iter().map(|item| render_dynamic(item, config)))
            }
            Entry::Native(kind) => {
                out.push(RenderedItem::Native { kind: *kind, text: config.label(kind.key(), kind.default_label()) })
            }
            Entry::Separator => out.push(RenderedItem::Separator),
            Entry::RecentProjects if recent.is_empty() => out.push(RenderedItem::Placeholder {
                id: "recent.none".into(),
                text: config.label("recent.none", "No Recent Projects"),
            }),
            Entry::RecentProjects => {
                let mut current_section: Option<&str> = None;
                for item in recent {
                    if let Some(sec) = &item.section
                        && current_section != Some(sec.id.as_str())
                    {
                        if current_section.is_some() {
                            out.push(RenderedItem::Separator);
                        }
                        out.push(RenderedItem::Placeholder {
                            id: sec.id.clone(),
                            text: config.label(&sec.id, &sec.label),
                        });
                        current_section = Some(sec.id.as_str());
                    }
                    out.push(RenderedItem::Action {
                        id: format!("{RECENT_PREFIX}{}", item.path),
                        text: item.label.clone(),
                        accel: None,
                        checked: None,
                    });
                }
            }
        }
    }
    out
}

fn structure_key(item: &RenderedItem) -> (u8, &str) {
    match item {
        RenderedItem::Submenu { id, .. } => (0, id.as_str()),
        RenderedItem::Action { id, checked: None, .. } => (1, id.as_str()),
        RenderedItem::Action { id, checked: Some(_), .. } => (5, id.as_str()),
        RenderedItem::Placeholder { id, .. } => (2, id.as_str()),
        RenderedItem::Native { kind, .. } => (3, kind.key()),
        RenderedItem::Separator => (4, ""),
    }
}

fn same_structure(previous: &[RenderedItem], next: &[RenderedItem]) -> bool {
    previous.len() == next.len()
        && previous.iter().zip(next).all(|(left, right)| structure_key(left) == structure_key(right))
}

fn same_toplevel(previous: &[RenderedMenu], next: &[RenderedMenu]) -> bool {
    previous.len() == next.len() && previous.iter().zip(next).all(|(left, right)| left.id == right.id)
}

/// Renders the spec into a Tauri menu.
pub fn build<R: Runtime>(
    app: &AppHandle<R>,
    os: Os,
    config: &MenuConfig,
    recent: &[RecentItem],
    disabled: &HashSet<String>,
) -> tauri::Result<Menu<R>> {
    build_rendered(app, &render_bar(&without_hidden(prepared_spec(app, os), config), config, recent), disabled)
}

fn build_rendered<R: Runtime>(
    app: &AppHandle<R>,
    menus: &[RenderedMenu],
    disabled: &HashSet<String>,
) -> tauri::Result<Menu<R>> {
    let menu = Menu::new(app)?;
    for rendered in menus {
        let submenu = Submenu::with_id(app, format!("submenu:{}", rendered.id), &rendered.title, true)?;
        append_rendered(app, &submenu, &rendered.items, disabled)?;
        // The Window menu is registered after `set_menu`: doing it here cannot see the submenu
        // on NSApp, so AppKit never adds the open-window list.
        #[cfg(target_os = "macos")]
        if rendered.id == "help" {
            submenu.set_as_help_menu_for_nsapp()?;
        }
        menu.append(&submenu)?;
    }
    Ok(menu)
}

fn append_rendered<R: Runtime>(
    app: &AppHandle<R>,
    parent: &Submenu<R>,
    items: &[RenderedItem],
    disabled: &HashSet<String>,
) -> tauri::Result<()> {
    for item in items {
        match item {
            RenderedItem::Submenu { id, title, current, items } => {
                let child = Submenu::with_id_and_native_icon(
                    app,
                    format!("submenu:{id}"),
                    title,
                    true,
                    current.then_some(NativeIcon::MenuOnState),
                )?;
                append_rendered(app, &child, items, disabled)?;
                parent.append(&child)?;
            }
            RenderedItem::Action { id, text, accel, checked: None } => {
                let enabled = item_enabled(id, disabled);
                parent.append(&MenuItem::with_id(app, id, text, enabled, accel.as_deref())?)?;
            }
            RenderedItem::Action { id, text, accel, checked: Some(checked) } => {
                let enabled = item_enabled(id, disabled);
                parent.append(&CheckMenuItem::with_id(app, id, text, enabled, *checked, accel.as_deref())?)?;
            }
            RenderedItem::Placeholder { id, text } => {
                parent.append(&MenuItem::with_id(app, id, text, false, None::<&str>)?)?;
            }
            RenderedItem::Native { kind, text } => parent.append(native_text(app, *kind, text)?.as_ref())?,
            RenderedItem::Separator => parent.append(&PredefinedMenuItem::separator(app)?)?,
        }
    }
    Ok(())
}

fn native_text<R: Runtime>(app: &AppHandle<R>, n: Native, text: &str) -> tauri::Result<Box<dyn IsMenuItem<R>>> {
    let t = Some(text);
    let item = match n {
        Native::Undo => PredefinedMenuItem::undo(app, t)?,
        Native::Redo => PredefinedMenuItem::redo(app, t)?,
        Native::Cut => PredefinedMenuItem::cut(app, t)?,
        Native::Copy => PredefinedMenuItem::copy(app, t)?,
        Native::Paste => PredefinedMenuItem::paste(app, t)?,
        Native::SelectAll => PredefinedMenuItem::select_all(app, t)?,
        Native::Services => PredefinedMenuItem::services(app, t)?,
        Native::Hide => PredefinedMenuItem::hide(app, t)?,
        Native::HideOthers => PredefinedMenuItem::hide_others(app, t)?,
        Native::ShowAll => PredefinedMenuItem::show_all(app, t)?,
        Native::Minimize => PredefinedMenuItem::minimize(app, t)?,
        Native::Zoom => PredefinedMenuItem::maximize(app, t)?,
        Native::BringAllToFront => PredefinedMenuItem::bring_all_to_front(app, t)?,
    };
    Ok(Box::new(item))
}

fn clear_submenu<R: Runtime>(submenu: &Submenu<R>) -> tauri::Result<()> {
    let len = submenu.items()?.len();
    for index in (0..len).rev() {
        submenu.remove_at(index)?;
    }
    Ok(())
}

fn existing_matches<R: Runtime>(existing: &MenuItemKind<R>, desired: &RenderedItem) -> bool {
    match (existing, desired) {
        (MenuItemKind::Submenu(submenu), RenderedItem::Submenu { id, .. }) => {
            submenu.id().as_ref() == format!("submenu:{id}").as_str()
        }
        (
            MenuItemKind::MenuItem(item),
            RenderedItem::Action { id, checked: None, .. } | RenderedItem::Placeholder { id, .. },
        ) => item.id().as_ref() == id.as_str(),
        (MenuItemKind::Check(item), RenderedItem::Action { id, checked: Some(_), .. }) => {
            item.id().as_ref() == id.as_str()
        }
        (MenuItemKind::Predefined(_), RenderedItem::Native { .. } | RenderedItem::Separator) => true,
        _ => false,
    }
}

/// Updates `submenu` to `next` without replacing the menu bar.
///
/// `allow_rebuild` is false for the macOS Window menu: AppKit appends the open-window
/// list to it, and clearing that menu drops the list. A structural change there falls
/// back to installing a new menu bar.
fn sync_children<R: Runtime>(
    app: &AppHandle<R>,
    submenu: &Submenu<R>,
    previous: &[RenderedItem],
    next: &[RenderedItem],
    disabled: &HashSet<String>,
    allow_rebuild: bool,
) -> bool {
    if !same_structure(previous, next) {
        return allow_rebuild
            && clear_submenu(submenu).is_ok()
            && append_rendered(app, submenu, next, disabled).is_ok();
    }
    let Ok(existing) = submenu.items() else { return false };
    let extras = !allow_rebuild && existing.len() > next.len();
    if existing.len() != next.len() && !extras {
        return allow_rebuild
            && clear_submenu(submenu).is_ok()
            && append_rendered(app, submenu, next, disabled).is_ok();
    }
    if existing.len() < next.len() {
        return false;
    }
    for (index, item) in next.iter().enumerate() {
        if &previous[index] == item {
            continue;
        }
        if !existing_matches(&existing[index], item)
            || !sync_item(app, &existing[index], &previous[index], item, disabled)
        {
            return false;
        }
    }
    true
}

fn sync_item<R: Runtime>(
    app: &AppHandle<R>,
    existing: &MenuItemKind<R>,
    previous: &RenderedItem,
    next: &RenderedItem,
    disabled: &HashSet<String>,
) -> bool {
    match (existing, previous, next) {
        (
            MenuItemKind::Submenu(submenu),
            RenderedItem::Submenu { title: previous_title, current: previous_current, items: previous_items, .. },
            RenderedItem::Submenu { title, current, items, .. },
        ) => {
            if previous_title != title && submenu.set_text(title).is_err() {
                return false;
            }
            if previous_current != current
                && submenu.set_native_icon(current.then_some(NativeIcon::MenuOnState)).is_err()
            {
                return false;
            }
            sync_children(app, submenu, previous_items, items, disabled, true)
        }
        (
            MenuItemKind::MenuItem(item),
            RenderedItem::Action { text: previous_text, accel: previous_accel, .. },
            RenderedItem::Action { text, accel, .. },
        ) => {
            accelerator_patchable(previous_accel.as_deref(), accel.as_deref())
                && (previous_text == text || item.set_text(text).is_ok())
                && (previous_accel == accel || item.set_accelerator(accel.as_deref()).is_ok())
        }
        (
            MenuItemKind::Check(item),
            RenderedItem::Action { text: previous_text, accel: previous_accel, checked: previous_checked, .. },
            RenderedItem::Action { text, accel, checked: Some(checked), .. },
        ) => {
            accelerator_patchable(previous_accel.as_deref(), accel.as_deref())
                && (previous_text == text || item.set_text(text).is_ok())
                && (previous_accel == accel || item.set_accelerator(accel.as_deref()).is_ok())
                && (*previous_checked == Some(*checked) || item.set_checked(*checked).is_ok())
        }
        (MenuItemKind::MenuItem(item), _, RenderedItem::Placeholder { text, .. }) => item.set_text(text).is_ok(),
        (MenuItemKind::Predefined(item), _, RenderedItem::Native { text, .. }) => item.set_text(text).is_ok(),
        _ => false,
    }
}

/// Whether an item's accelerator can change in place. On macOS muda's `set_accelerator(None)`
/// keeps the old key equivalent, so an item that loses its accelerator is built again.
fn accelerator_patchable(previous: Option<&str>, next: Option<&str>) -> bool {
    previous == next || next.is_some()
}

fn patch_menu<R: Runtime>(
    app: &AppHandle<R>,
    menu: &Menu<R>,
    previous: &[RenderedMenu],
    next: &[RenderedMenu],
    disabled: &HashSet<String>,
) -> bool {
    let Ok(items) = menu.items() else { return false };
    if items.len() != next.len() {
        return false;
    }
    for (index, rendered) in next.iter().enumerate() {
        if &previous[index] == rendered {
            continue;
        }
        let Some(submenu) = items[index].as_submenu() else { return false };
        if submenu.id().as_ref() != format!("submenu:{}", rendered.id).as_str() {
            return false;
        }
        if previous[index].title != rendered.title && submenu.set_text(&rendered.title).is_err() {
            return false;
        }
        if !sync_children(app, submenu, &previous[index].items, &rendered.items, disabled, rendered.id != "window") {
            return false;
        }
    }
    true
}

/// Whether the OS menu bar is used. Windows and Linux project windows are
/// frameless and draw IDEA's hamburger menu in their own title bar instead.
pub fn native_menu_bar() -> bool {
    cfg!(target_os = "macos")
}

/// The check state item `id` was last drawn with; `None` for a plain item.
fn rendered_check(menus: &[RenderedMenu], id: &str) -> Option<bool> {
    fn find(items: &[RenderedItem], id: &str) -> Option<bool> {
        items.iter().find_map(|item| match item {
            RenderedItem::Submenu { items, .. } => find(items, id),
            RenderedItem::Action { id: item_id, checked, .. } if item_id == id => *checked,
            _ => None,
        })
    }
    menus.iter().find_map(|menu| find(&menu.items, id))
}

/// Puts a clicked check item back to the state it was drawn with. muda flips it before the
/// event arrives, but the frontend owns the state: a click it ignores (a modal Settings
/// window, a failed save) must not leave a stale mark, and one it accepts comes back as a new
/// config that sets the mark through [`sync_item`].
pub fn restore_check<R: Runtime>(app: &AppHandle<R>, menu_state: &MenuState, id: &str) {
    fn walk<R: Runtime>(items: Vec<MenuItemKind<R>>, id: &str, checked: bool) -> bool {
        items.into_iter().any(|item| match item {
            MenuItemKind::Check(i) if i.id().as_ref() == id => {
                if i.is_checked().is_ok_and(|c| c != checked) {
                    let _ = i.set_checked(checked);
                }
                true
            }
            MenuItemKind::Submenu(s) => s.items().is_ok_and(|children| walk(children, id, checked)),
            _ => false,
        })
    }
    let Some(checked) = menu_state.rendered.lock().as_deref().and_then(|menus| rendered_check(menus, id)) else {
        return;
    };
    if let Some(menu) = app.menu()
        && let Ok(items) = menu.items()
    {
        walk(items, id, checked);
    }
}

/// Installs the app menu from the current config and recent list.
///
/// The first install, and a change of the top-level menu ids, calls `set_menu`.
/// On macOS that removes the menu bar and draws it again. Later updates compare the
/// visible items and edit only the submenus that changed, so switching project tabs
/// does not flash the menu bar.
pub fn install<R: Runtime>(app: &AppHandle<R>, menu_state: &MenuState, recent: &[ide_workspace::RecentProject]) {
    if !native_menu_bar() {
        return;
    }
    let home = dirs::home_dir();
    let items = recent_items(recent, &menu_state.remote_recent.lock(), home.as_deref());
    let config = menu_state.config.lock().clone();
    let disabled = menu_state.disabled.lock().clone();
    let rendered = render_bar(&without_hidden(prepared_spec(app, Os::current()), &config), &config, &items);
    let mut slot = menu_state.rendered.lock();
    if slot.as_ref() == Some(&rendered) {
        return;
    }
    let patched = match slot.as_ref() {
        Some(previous) if same_toplevel(previous, &rendered) => {
            app.menu().is_some_and(|menu| patch_menu(app, &menu, previous, &rendered, &disabled))
        }
        _ => false,
    };
    if patched {
        *slot = Some(rendered);
        return;
    }
    let installed = match build(app, Os::current(), &config, &items, &disabled).and_then(|menu| app.set_menu(menu)) {
        Ok(_) => {
            *slot = Some(rendered);
            true
        }
        Err(e) => {
            tracing::warn!("failed to build the app menu: {e}");
            false
        }
    };
    drop(slot);
    if installed {
        // After the menu bar is installed. Holding `rendered` across this would deadlock a menu
        // click on the main thread, which also takes that lock.
        #[cfg(target_os = "macos")]
        register_macos_windows_menu(app);
    }
}

/// Makes the Window submenu the macOS windows menu, so AppKit lists open windows under it.
///
/// Each item uses the window title (`project – file`, or the workspace name). muda can only
/// resolve the submenu once `set_menu` has attached it, and Tauri itself only does this for
/// the id `__tauri_window_menu__`.
#[cfg(target_os = "macos")]
fn register_macos_windows_menu<R: Runtime>(app: &AppHandle<R>) {
    let Some(menu) = app.menu() else { return };
    let Ok(items) = menu.items() else { return };
    for item in items {
        let Some(submenu) = item.as_submenu() else { continue };
        if submenu.id().as_ref() != "submenu:window" {
            continue;
        }
        if let Err(error) = submenu.set_as_windows_menu_for_nsapp() {
            tracing::warn!("failed to register the macOS Window menu: {error}");
        }
        return;
    }
}

