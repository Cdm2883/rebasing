//! Installing the `openidea` command: a symlink on `PATH` to the launcher
//! script in a macOS bundle, or a wrapper in a user's bin directory.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

pub const COMMAND: &str = "openidea";
const LAUNCHER: &str = "Contents/Resources/bin/openidea";
const SYSTEM_DIR: &str = "/usr/local/bin";

/// The launcher script of the bundle whose executable is `exe`; `None` outside a bundle.
pub fn bundled_launcher(exe: &Path) -> Option<PathBuf> {
    let launcher = exe.parent()?.parent()?.parent()?.join(LAUNCHER);
    launcher.is_file().then_some(launcher)
}

/// macOS runs a quarantined app from a random read-only copy until it is moved:
/// a link there would break on the next launch.
pub fn translocated(path: &Path) -> bool {
    path.to_string_lossy().contains("/AppTranslocation/")
}

/// Where the link goes: `~/.local/bin` when it is on `path_var` (no administrator
/// rights needed), else `/usr/local/bin`.
pub fn link_dir(path_var: Option<&OsStr>, home: Option<&Path>) -> PathBuf {
    let local = home.map(|h| h.join(".local/bin"));
    match (path_var, local) {
        (Some(var), Some(local)) if std::env::split_paths(var).any(|p| p == local) => local,
        _ => PathBuf::from(SYSTEM_DIR),
    }
}

/// Directories an earlier install may have used.
pub fn link_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    home.map(|h| h.join(".local/bin")).into_iter().chain([PathBuf::from(SYSTEM_DIR)]).collect()
}

/// The installed links among `dirs` (any OpenIDEA bundle's launcher).
pub fn installed(dirs: &[PathBuf]) -> Vec<PathBuf> {
    dirs.iter().map(|d| d.join(COMMAND)).filter(|l| is_launcher_link(l)).collect()
}

fn is_launcher_link(link: &Path) -> bool {
    std::fs::read_link(link).is_ok_and(|target| target.ends_with(LAUNCHER))
}

/// Links `dir/openidea` to `launcher`, asking for administrator rights when `dir`
/// is not writable. Refuses to replace an `openidea` that is not ours.
pub fn install(launcher: &Path, dir: &Path) -> io::Result<PathBuf> {
    let link = dir.join(COMMAND);
    if link.symlink_metadata().is_ok() && !is_launcher_link(&link) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists and is not an OpenIDEA command", link.display()),
        ));
    }
    let direct = std::fs::create_dir_all(dir).and_then(|()| {
        if link.symlink_metadata().is_ok() {
            std::fs::remove_file(&link)?;
        }
        symlink(launcher, &link)
    });
    match direct {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            privileged(&format!("mkdir -p {} && ln -sfn {} {}", quote(dir), quote(launcher), quote(&link)))?
        }
        result => result?,
    }
    Ok(link)
}

/// Removes `links`, asking for administrator rights where needed.
pub fn uninstall(links: &[PathBuf]) -> io::Result<()> {
    for link in links {
        match std::fs::remove_file(link) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => privileged(&format!("rm -f {}", quote(link)))?,
            result => result?,
        }
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "not supported on this platform"))
}

/// Runs `command` as root after the system's password prompt. Cancelling it is
/// [`io::ErrorKind::Interrupted`].
fn privileged(command: &str) -> io::Result<()> {
    if !cfg!(target_os = "macos") {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "administrator rights required"));
    }
    let script = format!("do shell script \"{}\" with administrator privileges", applescript_escape(command));
    let output = std::process::Command::new("/usr/bin/osascript").arg("-e").arg(script).output()?;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    // "User canceled. (-128)"
    let kind = if message.contains("(-128)") { io::ErrorKind::Interrupted } else { io::ErrorKind::PermissionDenied };
    Err(io::Error::new(kind, message))
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

fn applescript_escape(s: &str) -> String {
    s.replace('\\', r"\\").replace('"', "\\\"")
}

const WRAPPER_MARKER: &str = "OpenIDEA command launcher v1";

/// AppImages remount their executable on every launch. Keep the original image path.
pub fn stable_executable(exe: &Path, appimage: Option<&Path>) -> io::Result<PathBuf> {
    let path = appimage.unwrap_or(exe);
    if !path.is_absolute() || !path.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the OpenIDEA executable must be in a permanent location"));
    }
    Ok(path.to_path_buf())
}

pub fn wrapper_path(dir: &Path, windows: bool) -> PathBuf {
    dir.join(if windows { "openidea.cmd" } else { COMMAND })
}

fn wrapper(exe: &Path, windows: bool) -> io::Result<String> {
    let exe =
        exe.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the executable path is not UTF-8"))?;
    if exe.contains(['\r', '\n']) || (windows && exe.contains('"')) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the executable path contains unsupported characters"));
    }
    Ok(if windows {
        format!(
            "@echo off\r\nrem {WRAPPER_MARKER}\r\nsetlocal DisableDelayedExpansion\r\nfor /f \"tokens=2 delims=:\" %%c in ('\"%SystemRoot%\\System32\\chcp.com\"') do set \"_openidea_codepage=%%c\"\r\n\"%SystemRoot%\\System32\\chcp.com\" 65001 >nul\r\n\"{}\" --cli %*\r\nset \"_openidea_exit=%errorlevel%\"\r\n\"%SystemRoot%\\System32\\chcp.com\" %_openidea_codepage% >nul\r\nexit /b %_openidea_exit%\r\n",
            exe.replace('%', "%%")
        )
    } else {
        format!("#!/bin/sh\n# {WRAPPER_MARKER}\nexec {} --cli \"$@\"\n", quote(Path::new(exe)))
    })
}

pub fn is_wrapper(path: &Path, windows: bool) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink())
        && std::fs::read_to_string(path).is_ok_and(|text| {
            text.lines().nth(1) == Some(&format!("{} {WRAPPER_MARKER}", if windows { "rem" } else { "#" }))
        })
}

/// Never follows or overwrites a foreign file, even if it has the same command name.
pub fn install_wrapper(exe: &Path, dir: &Path, windows: bool) -> io::Result<PathBuf> {
    use std::io::Write;
    let text = wrapper(exe, windows)?;
    let path = wrapper_path(dir, windows);
    if path.symlink_metadata().is_ok() {
        if !is_wrapper(&path, windows) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} already exists and is not an OpenIDEA command", path.display()),
            ));
        }
        std::fs::remove_file(&path)?;
    }
    std::fs::create_dir_all(dir)?;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
    }
    file.write_all(text.as_bytes())?;
    Ok(path)
}

pub fn uninstall_wrapper(dir: &Path, windows: bool) -> io::Result<Vec<PathBuf>> {
    let path = wrapper_path(dir, windows);
    if !is_wrapper(&path, windows) {
        return Ok(vec![]);
    }
    std::fs::remove_file(&path)?;
    Ok(vec![path])
}

/// Preserve every unrelated PATH entry, including expandable environment variables.
pub fn windows_path(current: &str, dir: &str, add: bool) -> Option<String> {
    fn equal(a: &str, b: &str) -> bool {
        a.trim().trim_matches('"').trim_end_matches(['\\', '/']).eq_ignore_ascii_case(b.trim_end_matches(['\\', '/']))
    }
    let found = current.split(';').any(|entry| equal(entry, dir));
    if add {
        if found {
            return None;
        }
        Some(format!("{dir}{}{current}", if current.is_empty() { "" } else { ";" }))
    } else if found {
        Some(current.split(';').filter(|entry| !equal(entry, dir)).collect::<Vec<_>>().join(";"))
    } else {
        None
    }
}

#[cfg(windows)]
pub fn update_user_path(dir: &Path, add: bool) -> io::Result<()> {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, REG_EXPAND_SZ},
        types::{FromRegValue, ToRegValue},
    };
    let (environment, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey("Environment")?;
    let raw = match environment.get_raw_value("Path") {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let current = raw.as_ref().map(String::from_reg_value).transpose()?.unwrap_or_default();
    let Some(updated) = windows_path(&current, &dir.to_string_lossy(), add) else { return Ok(()) };
    let mut value = updated.to_reg_value();
    value.vtype = raw.as_ref().map_or(REG_EXPAND_SZ, |raw| raw.vtype.clone());
    environment.set_raw_value("Path", &value)?;
    let message: Vec<u16> = "Environment\0".encode_utf16().collect();
    // SAFETY: the terminated string stays alive for this bounded synchronous broadcast.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageTimeoutW(
            windows_sys::Win32::UI::WindowsAndMessaging::HWND_BROADCAST,
            windows_sys::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE,
            0,
            message.as_ptr() as isize,
            windows_sys::Win32::UI::WindowsAndMessaging::SMTO_ABORTIFHUNG,
            1000,
            std::ptr::null_mut(),
        );
    }
    Ok(())
}

pub struct Installation {
    pub path: PathBuf,
    /// Some when the user needs to add this directory to their shell's PATH.
    pub path_directory: Option<PathBuf>,
}

fn resolves_to(path_var: Option<&OsStr>, command: &Path) -> bool {
    path_var
        .and_then(|path| std::env::split_paths(path).map(|dir| dir.join(COMMAND)).find(|candidate| candidate.is_file()))
        .is_some_and(|candidate| candidate == command)
}

fn user_bin() -> io::Result<PathBuf> {
    if cfg!(windows) {
        dirs::data_local_dir().map(|dir| dir.join("OpenIDEA/bin"))
    } else {
        dirs::home_dir().map(|dir| dir.join(".local/bin"))
    }
    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no user directory for the openidea command"))
}

pub fn install_current() -> io::Result<Installation> {
    let exe = std::env::current_exe()?;
    if cfg!(target_os = "macos") {
        let launcher = bundled_launcher(&exe).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "install the command from the packaged OpenIDEA app")
        })?;
        if translocated(&launcher) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "move OpenIDEA to the Applications folder first",
            ));
        }
        let dir = link_dir(std::env::var_os("PATH").as_deref(), dirs::home_dir().as_deref());
        return Ok(Installation { path: install(&launcher, &dir)?, path_directory: None });
    }
    let image = if cfg!(target_os = "linux") { std::env::var_os("APPIMAGE").map(PathBuf::from) } else { None };
    let exe = stable_executable(&exe, image.as_deref())?;
    let dir = user_bin()?;
    let path = install_wrapper(&exe, &dir, cfg!(windows))?;
    #[cfg(windows)]
    update_user_path(&dir, true)?;
    let on_path = cfg!(windows) || resolves_to(std::env::var_os("PATH").as_deref(), &path);
    Ok(Installation { path, path_directory: (!on_path).then_some(dir) })
}

pub fn uninstall_current() -> io::Result<Vec<PathBuf>> {
    if cfg!(target_os = "macos") {
        let links = installed(&link_dirs(dirs::home_dir().as_deref()));
        uninstall(&links)?;
        return Ok(links);
    }
    let dir = user_bin()?;
    let path = wrapper_path(&dir, cfg!(windows));
    if is_wrapper(&path, cfg!(windows)) {
        #[cfg(windows)]
        update_user_path(&dir, false)?;
        return uninstall_wrapper(&dir, cfg!(windows));
    }
    Ok(vec![])
}

