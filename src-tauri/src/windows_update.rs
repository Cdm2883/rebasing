//! A process launched by Windows Installer (or another guarded parent) can inherit
//! RedirectionGuard (`ProcessRedirectionTrustPolicy` / `EnforceRedirectionTrust`) and
//! fail to traverse user junctions (e.g. Volta, Scoop, nvm, pnpm). Windows does not
//! allow a guarded parent to clear this mitigation on child processes via
//! `PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY`, so ask the desktop Explorer to open the
//! IDE before starting Tauri, giving the IDE and all its children a normal launch.

const MSI_RELAUNCH: &str = "--openidea-msi-relaunch";
#[cfg(windows)]
const ENFORCE_REDIRECTION_TRUST_FLAG: u32 = 1 << 0;

fn desktop_args(args: &str) -> Option<&str> {
    let mut parts = args.trim_start().splitn(2, [' ', '\t']);
    if parts.next()? != MSI_RELAUNCH {
        return None;
    }
    Some(parts.next().unwrap_or_default().trim_start())
}

/// Decides whether startup should reopen through the desktop shell and returns
/// the command-line arguments to forward.
///
/// Always strips [`MSI_RELAUNCH`] when present; otherwise reopens with the
/// original arguments whenever the current process inherited RedirectionGuard.
fn relaunch_args(raw_args: &str, redirection_trust_enforced: bool) -> Option<&str> {
    if let Some(args) = desktop_args(raw_args) {
        return Some(args);
    }
    redirection_trust_enforced.then(|| raw_args.trim_start())
}

#[cfg(windows)]
fn process_redirection_trust_enforced(handle: windows_sys::Win32::Foundation::HANDLE) -> Result<bool, std::io::Error> {
    use windows_sys::Win32::System::Threading::{GetProcessMitigationPolicy, ProcessRedirectionTrustPolicy};

    let mut flags: u32 = 0;
    let ok = unsafe {
        GetProcessMitigationPolicy(
            handle,
            ProcessRedirectionTrustPolicy,
            std::ptr::from_mut(&mut flags).cast(),
            std::mem::size_of::<u32>(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((flags & ENFORCE_REDIRECTION_TRUST_FLAG) != 0)
}

#[cfg(windows)]
fn current_process_redirection_trust_enforced() -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    process_redirection_trust_enforced(unsafe { GetCurrentProcess() }).unwrap_or(false)
}

#[cfg(windows)]
fn process_id_redirection_trust_enforced(pid: u32) -> Result<bool, std::io::Error> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    if pid == 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid process id"));
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let result = process_redirection_trust_enforced(handle);
    unsafe { CloseHandle(handle) };
    result
}

#[cfg(windows)]
fn shell_window_is_unguarded(hwnd: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    if hwnd == 0 {
        return false;
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd as windows_sys::Win32::Foundation::HWND, &mut pid) };
    matches!(process_id_redirection_trust_enforced(pid), Ok(false))
}

#[cfg(windows)]
pub fn relaunched_from_desktop() -> bool {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::Environment::GetCommandLineW;
    use windows::Win32::UI::Shell::PathGetArgsW;

    let has_msi_marker = std::env::args_os().nth(1).is_some_and(|arg| arg == MSI_RELAUNCH);
    let enforced = current_process_redirection_trust_enforced();
    if !has_msi_marker && !enforced {
        return false;
    }
    // Keep the exact quoting of the original arguments, including empty strings.
    let Ok(raw_args) = (unsafe { PathGetArgsW(GetCommandLineW()).to_string() }) else { return false };
    let Some(args) = relaunch_args(&raw_args, enforced) else { return false };
    if unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_err() {
        return false;
    }
    // Without the one-shot MSI marker, only reopen when Explorer itself is confirmed
    // unguarded so a guarded shell can never cause a relaunch loop.
    let result = open_from_desktop(args, !has_msi_marker);
    unsafe { CoUninitialize() };
    // A machine without Explorer (or with a guarded Explorer) still starts the IDE here.
    match result {
        Ok(true) => true,
        Ok(false) => false,
        Err(error) => {
            eprintln!("Rebasing: could not reopen from the desktop: {error}");
            false
        }
    }
}

#[cfg(windows)]
fn open_from_desktop(args: &str, require_unguarded_shell: bool) -> windows::core::Result<bool> {
    use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance, IDispatch, IServiceProvider};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::{
        CSIDL_DESKTOP, IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser,
        SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
    };
    use windows::core::{BSTR, Interface};

    let exe = std::env::current_exe()?;
    let cwd = std::env::current_dir()?;
    // Get the shell object hosted by the desktop Explorer, not an in-process Shell.Application.
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let desktop = VARIANT::from(CSIDL_DESKTOP as i32);
        let mut hwnd = 0;
        let dispatch =
            windows.FindWindowSW(&desktop, &VARIANT::default(), SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
        if require_unguarded_shell && !shell_window_is_unguarded(hwnd as isize) {
            return Ok(false);
        }
        let browser: IShellBrowser = dispatch.cast::<IServiceProvider>()?.QueryService(&SID_STopLevelBrowser)?;
        let background: IDispatch = browser.QueryActiveShellView()?.GetItemObject(SVGIO_BACKGROUND)?;
        let shell: IShellDispatch2 = background.cast::<IShellFolderViewDual>()?.Application()?.cast()?;
        shell.ShellExecute(
            &BSTR::from(exe.to_string_lossy().as_ref()),
            &VARIANT::from(args),
            &VARIANT::from(cwd.to_string_lossy().as_ref()),
            &VARIANT::from("open"),
            &VARIANT::from(1i32),
        )?;
        Ok(true)
    }
}

