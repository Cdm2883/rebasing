//! In-place updates of the Windows unpack-and-run distribution.

use ide_core::{IdeError, IdeResult};
use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};

/// `bytes` must already have passed the updater's signature verification.
pub fn install(exe: &Path, bytes: &[u8]) -> IdeResult<()> {
    let directory = exe.parent().ok_or_else(|| IdeError::invalid("executable has no parent directory"))?;
    let staging = tempfile::Builder::new().prefix(".openidea-update-").tempdir_in(directory)?;
    let files = unpack(bytes, staging.path(), exe)?;
    let mut replaced = Vec::new();
    for (source, target) in files {
        match replace_file(&source, &target) {
            Ok(backup) => replaced.push((target, backup)),
            Err(error) => {
                for (target, backup) in replaced.into_iter().rev() {
                    fs::remove_file(&target)?;
                    if let Some(backup) = backup {
                        fs::rename(&backup, &target).map_err(|restore| {
                            IdeError::internal(format!(
                                "{error}; restore {} from {}: {restore}",
                                target.display(),
                                backup.display()
                            ))
                        })?;
                    }
                }
                return Err(error);
            }
        }
    }
    Ok(())
}

/// Old executables stay locked until their process exits; retry cleanup on the next start.
pub fn cleanup(exe: &Path) {
    for target in [exe.to_path_buf(), exe.with_file_name("WebView2Loader.dll")] {
        let _ = fs::remove_file(backup_path(&target));
    }
}

fn unpack(bytes: &[u8], staging: &Path, exe: &Path) -> IdeResult<Vec<(PathBuf, PathBuf)>> {
    let invalid = |error| IdeError::invalid(format!("portable update archive: {error}"));
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(invalid)?;
    let mut files = Vec::new();
    let mut has_exe = false;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(invalid)?;
        let name = entry.name().map_err(invalid)?;
        let target = match name.as_ref() {
            "openidea.exe" => {
                has_exe = true;
                exe.to_path_buf()
            }
            "WebView2Loader.dll" => exe.with_file_name("WebView2Loader.dll"),
            name => return Err(IdeError::invalid(format!("unexpected portable update file: {name}"))),
        };
        if !entry.is_file() || entry.is_symlink() || files.iter().any(|(_, path)| path == &target) {
            return Err(IdeError::invalid("portable update contains a duplicate or non-regular file"));
        }
        let source = staging.join(name.as_ref());
        let mut file = fs::File::create(&source)?;
        io::copy(&mut entry, &mut file)?;
        file.sync_all()?;
        files.push((source, target));
    }
    if !has_exe {
        return Err(IdeError::invalid("portable update is missing openidea.exe"));
    }
    Ok(files)
}

fn replace_file(source: &Path, target: &Path) -> IdeResult<Option<PathBuf>> {
    let backup = if target.try_exists()? {
        if !target.is_file() {
            return Err(IdeError::invalid(format!("not an application file: {}", target.display())));
        }
        let backup = backup_path(target);
        if backup.try_exists()? {
            fs::remove_file(&backup)?;
        }
        // Windows forbids overwriting a running exe, but allows renaming it.
        fs::rename(target, &backup)?;
        Some(backup)
    } else {
        None
    };
    if let Err(error) = fs::rename(source, target) {
        if let Some(backup) = &backup {
            fs::rename(backup, target).map_err(|restore| {
                IdeError::internal(format!(
                    "{error}; restore {} from {}: {restore}",
                    target.display(),
                    backup.display()
                ))
            })?;
        }
        return Err(error.into());
    }
    Ok(backup)
}

fn backup_path(target: &Path) -> PathBuf {
    let mut path = target.as_os_str().to_os_string();
    path.push(".openidea-old");
    PathBuf::from(path)
}

