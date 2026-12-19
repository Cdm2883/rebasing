use serde::{Deserialize, Serialize};
use specta::Type;

/// The Windows OS build used by ConPTY; unavailable on other platforms or on query failure.
#[cfg(windows)]
pub fn windows_build_number() -> Option<u32> {
    use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

    let mut info =
        OSVERSIONINFOW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    // SAFETY: `info` is initialized and declares the size of the writable structure.
    let status = unsafe { RtlGetVersion(&mut info) };
    (status >= 0 && info.dwBuildNumber > 0).then_some(info.dwBuildNumber)
}

#[cfg(not(windows))]
pub fn windows_build_number() -> Option<u32> {
    None
}

/// A caption button of a frameless window's title bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum WindowButton {
    Minimize,
    Maximize,
    Close,
}

/// Which caption buttons the title bar shows on each side, in order from left to right.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct WindowButtonLayout {
    pub left: Vec<WindowButton>,
    pub right: Vec<WindowButton>,
}

impl Default for WindowButtonLayout {
    /// Minimise, maximise, close on the right (Windows, and Linux when the desktop says nothing).
    fn default() -> Self {
        Self { left: Vec::new(), right: vec![WindowButton::Minimize, WindowButton::Maximize, WindowButton::Close] }
    }
}

impl WindowButtonLayout {
    /// Reads GTK's `gtk-decoration-layout` (also GNOME's `button-layout`): button names separated
    /// by commas, the left side before the colon, e.g. `close,maximize,minimize:icon`. Names other
    /// than the three caption buttons (`icon`, `menu`, `appmenu`, `spacer`) are skipped, as are
    /// repeats. A value without any caption button is unusable for a frameless window: `None`.
    pub fn from_gtk_decoration_layout(layout: &str) -> Option<Self> {
        let mut seen = Vec::new();
        let mut side = |part: Option<&str>| {
            let mut buttons = Vec::new();
            for name in part.unwrap_or_default().split(',') {
                let button = match name.trim() {
                    "minimize" => WindowButton::Minimize,
                    "maximize" => WindowButton::Maximize,
                    "close" => WindowButton::Close,
                    _ => continue,
                };
                if !seen.contains(&button) {
                    seen.push(button);
                    buttons.push(button);
                }
            }
            buttons
        };
        // GTK splits at the first colon only; without one, every button is on the left.
        let mut parts = layout.splitn(2, ':');
        let left = side(parts.next());
        let right = side(parts.next());
        (!left.is_empty() || !right.is_empty()).then_some(Self { left, right })
    }

    /// The layout on Linux: the desktop's `gtk-decoration-layout` when a desktop session is running.
    /// Without one (WSLg, a bare compositor) GTK reports its built-in fallback, close only, which
    /// leaves no way to minimise or maximise the frameless window, so the default applies.
    pub fn for_linux(gtk_layout: Option<&str>, var: impl Fn(&str) -> Option<String>) -> Self {
        let desktop = ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP", "DESKTOP_SESSION"]
            .iter()
            .any(|key| var(key).is_some_and(|value| !value.trim().is_empty()));
        gtk_layout.filter(|_| desktop).and_then(Self::from_gtk_decoration_layout).unwrap_or_default()
    }
}

