use windows_sys::Win32::System::Diagnostics::Debug::{
    GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};

/// Call before starting threads or tools. Children inherit this mode, so a missing DLL
/// (for example in a broken Python install) produces an exit code instead of a modal dialog.
pub(super) fn quiet_error_dialogs() {
    // SAFETY: these APIs only read/write this process's error mode. Preserve inherited policy.
    unsafe { SetErrorMode(GetErrorMode() | SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX) };
}

