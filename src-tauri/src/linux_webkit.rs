//! WebKitGTK's DMA-BUF renderer fails on Wayland with the NVIDIA driver: the window
//! never shows and GDK logs "Error 71 (Protocol error) dispatching to Wayland display".
//! Turning the driver's explicit sync off for this process avoids it and keeps the
//! renderer, so that is done before the first web view is created. Turning the DMA-BUF
//! renderer off also avoids it, but then WebKit paints on the CPU and a tool window drag
//! stalls the UI for seconds; setting `WEBKIT_DISABLE_DMABUF_RENDERER=1` still does that.
//!
//! On Wayland, GTK's default input method goes through the compositor (text-input-v3).
//! With IBus behind it, a dead key waiting for its second key makes WebKit collapse every
//! new selection in the window to its caret (Select All, mouse drags, text fields) until a
//! composition completes. GTK's own IBus module does not, so IBus sessions use that.
//! Fcitx's GTK module is the other way round on GNOME: Wayland gives it only coordinates
//! inside the window, so with several monitors its candidate window opens on the wrong
//! one. Through the compositor (Mutter hands text-input to Fcitx's IBus frontend) it
//! follows the caret, so GNOME Wayland sessions drop `GTK_IM_MODULE=fcitx`.
//!
//! On X11 the same renderer with the NVIDIA proprietary driver can leave the web process
//! spinning inside the driver (`libnvidia-eglcore`) with the window frozen, and explicit
//! sync is a Wayland setting, so there the DMA-BUF renderer is turned off: slower panel
//! drags are better than a frozen window.
//!
//! WSLg's Wayland compositor has no usable GPU path for WebKitGTK (Mesa reports an
//! incompatible driver and the window stays blank); its X server works, so WSL uses X11
//! unless `GDK_BACKEND` is set.
//!
//! In VMware guests using the VMware SVGA II adapter (`vmwgfx`), WebKitGTK's DMA-BUF
//! renderer and accelerated compositing can leave the window blank on startup. Turning
//! both off falls back to software rendering unless the user already chose a setting.

const DISABLE_DMABUF: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";
const DISABLE_COMPOSITING: &str = "WEBKIT_DISABLE_COMPOSITING_MODE";
const DISABLE_EXPLICIT_SYNC: &str = "__NV_DISABLE_EXPLICIT_SYNC";
const IM_MODULE: &str = "GTK_IM_MODULE";

/// The WebKitGTK release the app runs against, as the linked library reports it.
#[cfg(target_os = "linux")]
pub fn version() -> (u32, u32, u32) {
    // SAFETY: the version getters are pure functions compiled into the linked WebKitGTK.
    unsafe {
        (
            webkit2gtk_sys::webkit_get_major_version(),
            webkit2gtk_sys::webkit_get_minor_version(),
            webkit2gtk_sys::webkit_get_micro_version(),
        )
    }
}

/// Run before other threads start (`set_var`).
#[cfg(target_os = "linux")]
pub fn configure() {
    if use_x11_on_wsl(|k| std::env::var(k).ok()) {
        tracing::info!("WSLg: GDK_BACKEND=x11");
        unsafe { std::env::set_var("GDK_BACKEND", "x11") };
    }
    let nvidia = ["/proc/driver/nvidia/version", "/sys/module/nvidia"].iter().any(|p| std::path::Path::new(p).exists());
    if disable_explicit_sync(|k| std::env::var(k).ok(), nvidia) {
        tracing::info!("Wayland with the NVIDIA driver: {DISABLE_EXPLICIT_SYNC}=1");
        unsafe { std::env::set_var(DISABLE_EXPLICIT_SYNC, "1") };
    }
    if disable_dmabuf_on_x11(|k| std::env::var(k).ok(), nvidia) {
        tracing::info!("X11 with the NVIDIA driver: {DISABLE_DMABUF}=1");
        unsafe { std::env::set_var(DISABLE_DMABUF, "1") };
    }
    if disable_hardware_rendering_on_vmware(|k| std::env::var(k).ok(), has_vmware_gpu) {
        tracing::info!("VMware SVGA II (vmwgfx): {DISABLE_DMABUF}=1 {DISABLE_COMPOSITING}=1");
        unsafe {
            std::env::set_var(DISABLE_DMABUF, "1");
            std::env::set_var(DISABLE_COMPOSITING, "1");
        }
    }
    if use_ibus_module(|k| std::env::var(k).ok(), gtk_ibus_module_installed) {
        tracing::info!("Wayland with IBus: {IM_MODULE}=ibus");
        unsafe { std::env::set_var(IM_MODULE, "ibus") };
    }
    if drop_fcitx_module(|k| std::env::var(k).ok()) {
        tracing::info!("GNOME Wayland with Fcitx: input method through the compositor");
        unsafe { std::env::remove_var(IM_MODULE) };
    }
}

/// GNOME on Wayland with Fcitx's GTK module selected (the session default `im-config` and
/// Fcitx's setup write).
fn drop_fcitx_module(var: impl Fn(&str) -> Option<String>) -> bool {
    let gnome = var("XDG_CURRENT_DESKTOP").is_some_and(|d| d.split(':').any(|d| d.eq_ignore_ascii_case("gnome")));
    gnome && var(IM_MODULE).is_some_and(|m| matches!(m.trim(), "fcitx" | "fcitx5")) && gdk_wayland(&var)
}

/// Under WSL with WSLg's X server available, unless the user chose a GDK backend.
fn use_x11_on_wsl(var: impl Fn(&str) -> Option<String>) -> bool {
    let set = |k: &str| var(k).is_some_and(|v| !v.is_empty());
    (set("WSL_DISTRO_NAME") || set("WSL_INTEROP")) && set("DISPLAY") && !set("GDK_BACKEND")
}

/// GTK 3's IBus input method module (`ibus-gtk3`), wherever the distribution keeps it.
#[cfg(target_os = "linux")]
fn gtk_ibus_module_installed() -> bool {
    const MODULE: &str = "gtk-3.0/3.0.0/immodules/im-ibus.so";
    let lib_dirs = ["/usr/lib", "/usr/lib64", "/usr/local/lib"];
    lib_dirs.iter().any(|dir| {
        let dir = std::path::Path::new(dir);
        dir.join(MODULE).exists()
            || std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .any(|multiarch| multiarch.path().join(MODULE).exists())
    })
}

/// A Wayland session whose input method is IBus, unless the user chose a GTK module.
fn use_ibus_module(var: impl Fn(&str) -> Option<String>, module_installed: impl FnOnce() -> bool) -> bool {
    if var(IM_MODULE).is_some_and(|v| !v.is_empty()) || !gdk_wayland(&var) {
        return false;
    }
    let ibus = var("XMODIFIERS").is_some_and(|v| v.split_whitespace().any(|m| m == "@im=ibus"));
    ibus && module_installed()
}

/// Applies Appearance › Smooth scrolling to every new web view
#[cfg(target_os = "linux")]
pub fn smooth_scrolling_plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    use tauri::Manager;
    tauri::plugin::Builder::new("linux-smooth-scrolling")
        .on_webview_ready(|webview| {
            let enabled = webview
                .try_state::<crate::state::AppState>()
                .is_some_and(|s| s.global_settings.effective().appearance.smooth_scrolling);
            let _ = webview.with_webview(move |platform| set_smooth_scrolling(&platform, enabled));
        })
        .build()
}

#[cfg(target_os = "linux")]
pub fn set_smooth_scrolling(platform: &tauri::webview::PlatformWebview, enabled: bool) {
    use webkit2gtk::{SettingsExt, WebViewExt};
    if let Some(settings) = platform.inner().settings() {
        settings.set_enable_smooth_scrolling(enabled);
    }
}

/// A Wayland session on the NVIDIA driver, unless the user already chose a workaround
/// (either variable set keeps their setting).
fn disable_explicit_sync(var: impl Fn(&str) -> Option<String>, nvidia: bool) -> bool {
    if !nvidia || var(DISABLE_DMABUF).is_some() || var(DISABLE_EXPLICIT_SYNC).is_some() {
        return false;
    }
    gdk_wayland(&var)
}

/// An X11 session on the NVIDIA driver, unless the user already chose a workaround.
fn disable_dmabuf_on_x11(var: impl Fn(&str) -> Option<String>, nvidia: bool) -> bool {
    if !nvidia || var(DISABLE_DMABUF).is_some() || var(DISABLE_EXPLICIT_SYNC).is_some() || gdk_wayland(&var) {
        return false;
    }
    var("DISPLAY").is_some_and(|v| !v.is_empty())
}

/// A session on VMware's SVGA II (`vmwgfx`) virtual GPU, unless the user already chose a
/// WebKit rendering setting.
fn disable_hardware_rendering_on_vmware(
    var: impl Fn(&str) -> Option<String>,
    vmware_gpu: impl FnOnce() -> bool,
) -> bool {
    if var(DISABLE_DMABUF).is_some() || var(DISABLE_COMPOSITING).is_some() {
        return false;
    }
    vmware_gpu()
}

/// True when a DRM card is bound to VMware's SVGA II (`vmwgfx`) kernel driver.
#[cfg(target_os = "linux")]
fn has_vmware_gpu() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_name().to_str().is_some_and(is_drm_card_entry)
            && std::fs::read_link(entry.path().join("device/driver"))
                .ok()
                .is_some_and(|target| is_vmwgfx_driver_path(&target))
    })
}

/// A DRM card directory name under `/sys/class/drm` (e.g. `card0`), excluding connectors
/// like `card0-Virtual-1` and render nodes like `renderD128`.
fn is_drm_card_entry(name: &str) -> bool {
    name.strip_prefix("card").is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether a `/sys/class/drm/card*/device/driver` symlink target resolves to `vmwgfx`.
fn is_vmwgfx_driver_path(target: &std::path::Path) -> bool {
    target.file_name().and_then(|n| n.to_str()) == Some("vmwgfx")
}

/// GDK will open a Wayland display (it tries the backends of `GDK_BACKEND` in order).
fn gdk_wayland(var: &impl Fn(&str) -> Option<String>) -> bool {
    let wayland_display = var("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    let backend =
        var("GDK_BACKEND").is_none_or(|b| matches!(b.split(',').next().map(str::trim), Some("wayland" | "*" | "")));
    wayland_display && backend
}

