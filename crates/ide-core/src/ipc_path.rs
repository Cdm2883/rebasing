//! Paths on the IPC boundary are `/`-separated on every OS, so the UI can split,
//! join and compare them without caring about Windows. Path fields of IPC types
//! are [`IpcPath`]: a `PathBuf` (derefs to `Path`) that serializes `C:\a\b` (and `\\?\C:\a\b`) as
//! `C:/a/b` and is a plain `string` in the generated bindings.
//!
//! Incoming paths need nothing: Windows accepts `C:/a/b`, and `Path` equality
//! and hashing are component-wise.

use std::borrow::Borrow;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// `p` as the UI sees it: `C:\a\b`, `c:\a\b` and `\\?\C:\a\b` become `C:/a/b`.
pub fn to_ipc(p: &Path) -> String {
    #[cfg(windows)]
    {
        let mut s = dunce::simplified(p).to_string_lossy().replace('\\', "/");
        // The UI compares path strings; a drive letter is case-insensitive.
        if s.as_bytes().get(1) == Some(&b':') {
            s[..1].make_ascii_uppercase();
        }
        s
    }
    #[cfg(not(windows))]
    {
        p.to_string_lossy().into_owned()
    }
}

/// A path field of an IPC type.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, specta::Type)]
#[specta(transparent)]
pub struct IpcPath(#[specta(type = String)] pub PathBuf);

impl IpcPath {
    pub fn into_path_buf(self) -> PathBuf {
        self.0
    }
}

impl Serialize for IpcPath {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&to_ipc(&self.0))
    }
}

impl<'de> Deserialize<'de> for IpcPath {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        PathBuf::deserialize(d).map(Self)
    }
}

impl Deref for IpcPath {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for IpcPath {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Borrow<Path> for IpcPath {
    fn borrow(&self) -> &Path {
        &self.0
    }
}

impl From<PathBuf> for IpcPath {
    fn from(p: PathBuf) -> Self {
        Self(p)
    }
}

impl From<&Path> for IpcPath {
    fn from(p: &Path) -> Self {
        Self(p.to_path_buf())
    }
}

impl From<&PathBuf> for IpcPath {
    fn from(p: &PathBuf) -> Self {
        Self(p.clone())
    }
}

impl From<String> for IpcPath {
    fn from(p: String) -> Self {
        Self(p.into())
    }
}

impl From<&str> for IpcPath {
    fn from(p: &str) -> Self {
        Self(p.into())
    }
}

impl From<IpcPath> for PathBuf {
    fn from(p: IpcPath) -> Self {
        p.0
    }
}

impl PartialEq<PathBuf> for IpcPath {
    fn eq(&self, other: &PathBuf) -> bool {
        self.0 == *other
    }
}

impl PartialEq<Path> for IpcPath {
    fn eq(&self, other: &Path) -> bool {
        self.0 == other
    }
}

impl PartialEq<&Path> for IpcPath {
    fn eq(&self, other: &&Path) -> bool {
        self.0 == *other
    }
}

impl PartialEq<IpcPath> for PathBuf {
    fn eq(&self, other: &IpcPath) -> bool {
        *self == other.0
    }
}

