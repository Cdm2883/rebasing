//! Locating an installed Unreal Engine.
//!
//! A launcher install registers its directory per version under `HKLM` and a source build under
//! `HKCU`, keyed by whatever the `.uproject`'s `EngineAssociation` names.

use std::path::PathBuf;

/// A registered engine, keyed by whatever the machine calls it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineInstall {
    /// `5.8` for a launcher install, a GUID-like key for a source build.
    pub id: String,
    pub root: PathBuf,
}

impl EngineInstall {
    /// The editor executable, which runs every start-up mode.
    pub fn editor(&self) -> PathBuf {
        self.root.join("Engine").join("Binaries").join("Win64").join("UnrealEditor.exe")
    }
}

/// The engine `association` names, following Unreal's own lookup: the association is the key a
/// registered directory is stored under, so an unknown or empty one locates nothing.
pub fn locate(association: Option<&str>) -> Option<EngineInstall> {
    pick(installed(), association)
}

fn pick(installs: Vec<EngineInstall>, association: Option<&str>) -> Option<EngineInstall> {
    let id = association?;
    // A registered directory that is gone is a leftover from an uninstalled engine.
    installs.into_iter().find(|i| i.id.eq_ignore_ascii_case(id) && i.root.is_dir())
}

#[cfg(windows)]
fn installed() -> Vec<EngineInstall> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    let mut out = Vec::new();
    if let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\EpicGames\Unreal Engine") {
        for id in key.enum_keys().flatten() {
            let Ok(sub) = key.open_subkey(&id) else { continue };
            let Ok(dir) = sub.get_value::<String, _>("InstalledDirectory") else { continue };
            if !dir.trim().is_empty() {
                out.push(EngineInstall { id, root: PathBuf::from(dir) });
            }
        }
    }
    if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"SOFTWARE\Epic Games\Unreal Engine\Builds") {
        for (id, _) in key.enum_values().flatten() {
            let Ok(dir) = key.get_value::<String, _>(&id) else { continue };
            if !dir.trim().is_empty() {
                out.push(EngineInstall { id, root: PathBuf::from(dir) });
            }
        }
    }
    out
}

#[cfg(not(windows))]
fn installed() -> Vec<EngineInstall> {
    Vec::new()
}
