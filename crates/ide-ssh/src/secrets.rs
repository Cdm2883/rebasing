//! Saved passwords (SSH passwords / key passphrases by configuration id, git HTTPS
//! credentials, the HTTP proxy's) in the OS credential store: Windows Credential
//! Manager, the macOS Keychain, the Secret Service on Linux. The file at `path` only
//! indexes them (an id and the keys, never a secret); owner-only on Unix.
//!
//! Older versions kept the secrets themselves in that file: they are moved to the
//! credential store on first use. Without a credential store (a headless Linux
//! host) such a file is still read and forgetting a secret rewrites it without
//! that one, but no new secret is written to disk: saving fails and callers keep
//! the secret for the session only.

use ide_core::{IdeError, IdeResult};
pub use keyring_core::{Error as StoreError, Result as StoreResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SERVICE: &str = "ai.l0ng.openidea";

/// Serialises read-modify-write of the index files (several stores may share one).
static LOCK: Mutex<()> = Mutex::new(());

/// Reads the secrets of an older version's file, by key (`None`: not that format).
pub type Legacy = fn(serde_json::Value) -> Option<BTreeMap<String, String>>;

#[derive(Clone, Copy, Deserialize, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum LegacyPasswordAction {
    Check,
    Retry,
    RemovePlaintext,
}

/// Where the secrets are kept: the default credential store, or a stand-in in tests.
pub trait Vault: Send + Sync {
    fn available(&self) -> bool;
    fn get(&self, service: &str, key: &str) -> StoreResult<String>;
    fn set(&self, service: &str, key: &str, secret: &str) -> StoreResult<()>;
    fn delete(&self, service: &str, key: &str) -> StoreResult<()>;
}

/// `keyring_core`'s default store: the OS's, unless a test installed another one.
struct DefaultStore;

impl DefaultStore {
    fn entry(&self, service: &str, key: &str) -> StoreResult<keyring_core::Entry> {
        if !self.available() {
            return Err(StoreError::NoDefaultStore);
        }
        keyring_core::Entry::new(service, key)
    }
}

impl Vault for DefaultStore {
    fn available(&self) -> bool {
        if keyring_core::get_default_store().is_some() {
            return true;
        }
        static WARNED: std::sync::Once = std::sync::Once::new();
        match keyring::Entry::store_status() {
            Ok(()) => true,
            Err(e) => {
                WARNED.call_once(|| tracing::warn!("saved passwords: no credential store: {e}"));
                false
            }
        }
    }

    fn get(&self, service: &str, key: &str) -> StoreResult<String> {
        self.entry(service, key)?.get_password()
    }

    fn set(&self, service: &str, key: &str, secret: &str) -> StoreResult<()> {
        self.entry(service, key)?.set_password(secret)
    }

    fn delete(&self, service: &str, key: &str) -> StoreResult<()> {
        self.entry(service, key)?.delete_credential()
    }
}

pub struct SecretFile {
    path: PathBuf,
    legacy: Legacy,
    vault: Arc<dyn Vault>,
    keep_legacy_until_moved: bool,
}

/// The file's contents. `id` keeps the credentials of different data directories
/// (and of tests) apart in the one OS store.
#[derive(Serialize, Deserialize)]
struct Index {
    id: String,
    keys: BTreeSet<String>,
}

enum Stored {
    Index(Index),
    Legacy(BTreeMap<String, String>),
}

enum Contents {
    Index(Index),
    /// An older version's file that could not be moved, and why.
    Plaintext(BTreeMap<String, String>, String),
}

fn service(id: &str) -> String {
    format!("{SERVICE}/{id}")
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Runs a credential-store operation off the async runtime.
///
/// The Linux Secret Service client is blocking (`zbus`) and starts a runtime of
/// its own; calling it while a runtime already drives the current thread panics
/// with "Cannot start a runtime from within a runtime". The store may also wait
/// on an OS prompt, so run it on a plain thread when called from async code.
fn off_runtime<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    if tokio::runtime::Handle::try_current().is_err() {
        return f();
    }
    std::thread::scope(|scope| match scope.spawn(f).join() {
        Ok(value) => value,
        Err(panic) => std::panic::resume_unwind(panic),
    })
}

impl SecretFile {
    pub fn new(path: PathBuf) -> Self {
        Self::with_legacy(path, |v| serde_json::from_value(v).ok())
    }

    /// For the startup migration with a user-visible choice to retry or discard.
    pub(crate) fn ssh_passwords(path: PathBuf) -> Self {
        Self { keep_legacy_until_moved: true, ..Self::new(path) }
    }

    pub fn with_legacy(path: PathBuf, legacy: Legacy) -> Self {
        Self::with_vault(path, legacy, Arc::new(DefaultStore))
    }

    pub fn with_vault(path: PathBuf, legacy: Legacy, vault: Arc<dyn Vault>) -> Self {
        Self { path, legacy, vault, keep_legacy_until_moved: false }
    }

    pub fn get(&self, key: &str) -> Option<String> {
        off_runtime(|| {
            let _g = LOCK.lock();
            match self.load() {
                Contents::Index(mut index) if index.keys.contains(key) => {
                    match self.vault.get(&service(&index.id), key) {
                        Ok(secret) => Some(secret),
                        Err(StoreError::NoEntry) => {
                            // Removed outside the app: stop listing it.
                            index.keys.remove(key);
                            self.write_logged(&index);
                            None
                        }
                        Err(e) => {
                            tracing::warn!("saved passwords: {key}: {e}");
                            None
                        }
                    }
                }
                Contents::Index(_) => None,
                Contents::Plaintext(mut old, _) => old.remove(key),
            }
        })
    }

    pub fn set(&self, key: &str, secret: &str) -> IdeResult<()> {
        off_runtime(|| {
            let _g = LOCK.lock();
            let mut index = match self.load() {
                Contents::Index(index) => index,
                Contents::Plaintext(_, why) => return Err(unavailable(&why)),
            };
            let service = service(&index.id);
            self.vault.set(&service, key, secret).map_err(|e| unavailable(&e.to_string()))?;
            if index.keys.insert(key.to_owned())
                && let Err(e) = self.write(&index)
            {
                let _ = self.vault.delete(&service, key);
                return Err(e);
            }
            Ok(())
        })
    }

    pub fn delete(&self, key: &str) {
        off_runtime(|| {
            let _g = LOCK.lock();
            match self.load() {
                Contents::Index(mut index) => {
                    if !index.keys.contains(key) {
                        return;
                    }
                    match self.vault.delete(&service(&index.id), key) {
                        Ok(()) | Err(StoreError::NoEntry) => {}
                        Err(e) => {
                            // Kept in the index so that the next delete tries again.
                            tracing::warn!("saved passwords: could not forget {key}: {e}");
                            return;
                        }
                    }
                    index.keys.remove(key);
                    self.write_logged(&index);
                }
                Contents::Plaintext(mut old, _) => {
                    if old.remove(key).is_none() {
                        return;
                    }
                    // A move halfway may have copied it already.
                    if let Some(id) = self.pending_id()
                        && let Err(e) = self.vault.delete(&service(&id), key)
                        && !matches!(e, StoreError::NoEntry)
                    {
                        tracing::warn!("saved passwords: could not forget {key}: {e}");
                        return;
                    }
                    self.write_logged(&old);
                }
            }
        })
    }

    /// Every stored key, sorted (the secrets themselves stay private).
    pub fn keys(&self) -> Vec<String> {
        off_runtime(|| {
            let _g = LOCK.lock();
            match self.load() {
                Contents::Index(index) => index.keys.into_iter().collect(),
                Contents::Plaintext(old, _) => old.into_keys().collect(),
            }
        })
    }

    fn read(&self) -> std::io::Result<Stored> {
        use std::io::{Error, ErrorKind};
        let bytes = match std::fs::read(&self.path) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(Stored::Index(Index { id: new_id(), keys: BTreeSet::new() }));
            }
            other => other?,
        };
        let value = serde_json::from_slice::<serde_json::Value>(&bytes)
            .map_err(|_| Error::new(ErrorKind::InvalidData, "invalid JSON"))?;
        if let Ok(index) = serde_json::from_value::<Index>(value.clone()) {
            return Ok(Stored::Index(index));
        }
        (self.legacy)(value).map(Stored::Legacy).ok_or_else(|| Error::new(ErrorKind::InvalidData, "unknown format"))
    }

    fn load(&self) -> Contents {
        match self.read() {
            Ok(Stored::Index(index)) => Contents::Index(index),
            Ok(Stored::Legacy(old)) => self.migrate(old),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => self.set_aside(&e.to_string()),
            Err(e) => Contents::Plaintext(BTreeMap::new(), format!("{}: {e}", self.path.display())),
        }
    }

    /// `Some` means plaintext remains. Never overwrite an index that another window
    /// already migrated; an unreadable file is set aside, as on any other access.
    pub(crate) fn resolve_legacy(&self, action: LegacyPasswordAction) -> IdeResult<Option<String>> {
        off_runtime(|| {
            let _g = LOCK.lock();
            let old = match self.read() {
                Ok(Stored::Legacy(old)) => old,
                Ok(Stored::Index(_)) => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                    return match self.set_aside(&e.to_string()) {
                        Contents::Index(_) => Ok(None),
                        Contents::Plaintext(_, why) => Err(unavailable(&why)),
                    };
                }
                Err(e) => return Err(unavailable(&format!("{}: {e}", self.path.display()))),
            };
            if matches!(action, LegacyPasswordAction::Check) && !old.is_empty() {
                return Ok(Some("Migration is incomplete.".into()));
            }
            if matches!(action, LegacyPasswordAction::RemovePlaintext) || old.is_empty() {
                // A partial move may already have secured some keys. Preserve their
                // namespace without needing the vault to be unlocked to remove plaintext.
                let pending = self.pending_path();
                let index = match std::fs::read_to_string(&pending) {
                    Ok(id) if !id.trim().is_empty() => Index { id: id.trim().into(), keys: old.into_keys().collect() },
                    Ok(_) => return Err(unavailable("empty migration id")),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Index { id: new_id(), keys: BTreeSet::new() },
                    Err(e) => return Err(unavailable(&format!("{}: {e}", pending.display()))),
                };
                self.write(&index)?;
                if let Err(e) = std::fs::remove_file(&pending)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!("saved passwords: could not remove {}: {e}", pending.display());
                }
                return Ok(None);
            }
            Ok(match self.migrate(old) {
                Contents::Index(_) => None,
                Contents::Plaintext(_, why) => Some(why),
            })
        })
    }

    /// An unreadable file is renamed rather than overwritten (it may index
    /// credentials, or hold secrets); the store starts over.
    fn set_aside(&self, why: &str) -> Contents {
        let aside = self.path.with_extension(format!("json.unreadable-{}", new_id()));
        tracing::warn!("saved passwords: {}: {why}; moved to {}", self.path.display(), aside.display());
        if let Err(e) = std::fs::rename(&self.path, &aside) {
            // Not overwritten either: nothing is saved until it can be moved.
            return Contents::Plaintext(BTreeMap::new(), format!("{}: {e}", self.path.display()));
        }
        Contents::Index(Index { id: new_id(), keys: BTreeSet::new() })
    }

    fn pending_path(&self) -> PathBuf {
        self.path.with_extension("json.migrating")
    }

    /// The id of a move that has not finished (see [`SecretFile::migrate`]).
    fn pending_id(&self) -> Option<String> {
        let id = std::fs::read_to_string(self.pending_path()).ok()?;
        Some(id.trim().to_owned()).filter(|id| !id.is_empty())
    }

    /// Moves an older version's secrets to the credential store, key by key; a secret
    /// the store refuses for good (too long, say) is forgotten unless the caller
    /// offers explicit recovery. The old file is replaced only when everything else was moved.
    /// Until then the id waits in `<file>.migrating`, so a retry after a failure or a
    /// crash overwrites the same credentials instead of copying them again.
    fn migrate(&self, old: BTreeMap<String, String>) -> Contents {
        if !self.vault.available() {
            return Contents::Plaintext(old, "no credential store".into());
        }
        let pending = self.pending_path();
        let id = match self.pending_id() {
            Some(id) => id,
            None => {
                let id = new_id();
                if let Err(e) = std::fs::write(&pending, &id) {
                    return Contents::Plaintext(old, format!("{}: {e}", pending.display()));
                }
                id
            }
        };
        let mut index = Index { id, keys: BTreeSet::new() };
        for (key, secret) in &old {
            match self.vault.set(&service(&index.id), key, secret) {
                Ok(()) => {
                    index.keys.insert(key.clone());
                }
                Err(e @ (StoreError::TooLong(..) | StoreError::Invalid(..))) if !self.keep_legacy_until_moved => {
                    tracing::warn!("saved passwords: {key} does not fit the credential store and is forgotten: {e}");
                }
                Err(e) => {
                    tracing::warn!("saved passwords: could not move {key} to the credential store: {e}");
                    return Contents::Plaintext(old, e.to_string());
                }
            }
        }
        if let Err(e) = self.write(&index) {
            return Contents::Plaintext(old, e.message);
        }
        let _ = std::fs::remove_file(&pending);
        Contents::Index(index)
    }

    fn write_logged(&self, contents: &impl Serialize) {
        if let Err(e) = self.write(contents) {
            tracing::warn!("{}", e.message);
        }
    }

    fn write(&self, contents: &impl Serialize) -> IdeResult<()> {
        let err = |e: std::io::Error| IdeError::unavailable(format!("saved passwords: {}: {e}", self.path.display()));
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(err)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let bytes = serde_json::to_vec_pretty(contents).map_err(|e| IdeError::internal(e.to_string()))?;
        std::io::Write::write_all(&mut options.open(&tmp).map_err(err)?, &bytes).map_err(err)?;
        std::fs::rename(&tmp, &self.path).map_err(err)
    }
}

fn unavailable(why: &str) -> IdeError {
    IdeError::unavailable(format!("saved passwords: {why}"))
}

/// The passphrase macOS's `ssh` keeps for identity file `key` in the login Keychain
/// (`ssh-add --apple-use-keychain`), which `UseKeychain yes` reads.
pub(crate) fn openssh_keychain_passphrase(key: &Path) -> Option<String> {
    let store = DefaultStore;
    if !store.available() {
        return None;
    }
    store.get("OpenSSH", &key.to_string_lossy()).ok()
}

