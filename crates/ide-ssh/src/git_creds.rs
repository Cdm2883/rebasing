//! Saved git HTTPS credentials, in the app's own secret store (next to the SSH
//! passwords), never in git's global configuration. Answers to askpass prompts
//! are remembered only after the git command that used them succeeded, and a
//! stored credential that fails authentication is forgotten so the next command
//! asks again.

use crate::secrets::SecretFile;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// A stored credential: `user` answered `Username for …`, `secret` the password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitCredential {
    pub user: String,
    pub secret: String,
}

/// What [`GitCredentials::lookup`] decided for a prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitAnswer {
    /// Answer the prompt with this text without asking the user.
    Auto(String),
    /// Nothing stored; the dialog may offer to remember a new credential.
    PromptNew,
}

/// Shared store: a [`SecretFile`] of `scheme://host[:port]` → `user\nsecret`, plus the
/// state of each git command currently running (credentials it consumed and
/// answers to save when it succeeds).
#[derive(Clone)]
pub struct GitCredentials {
    saved: Arc<SecretFile>,
    sessions: Arc<Mutex<HashMap<u64, Session>>>,
}

#[derive(Default)]
struct Session {
    /// Stored credentials this command used (possibly wrong): forgotten if the
    /// command fails with an authentication error.
    used: HashMap<String, GitCredential>,
    /// `scheme://host[:port]` → credential the user asked to remember: written when the
    /// command succeeds.
    pending: HashMap<String, GitCredential>,
}

/// Global instance: the askpass server and every `git` child process agree on it.
static INSTANCE: Mutex<Option<GitCredentials>> = Mutex::new(None);

/// Installs the store of `path` (the app's data directory). Called once at
/// start-up; git prompts before that are simply not remembered.
pub fn init(path: PathBuf) {
    *INSTANCE.lock() = Some(GitCredentials { saved: Arc::new(SecretFile::new(path)), sessions: Arc::default() });
}

/// The installed store, if start-up got that far.
pub fn get() -> Option<GitCredentials> {
    INSTANCE.lock().clone()
}

/// `scheme://host[:port]` of an HTTPS prompt (`Username for 'https://host'` /
/// `Password for 'https://user@host'`), or `ssh-key:<path>` of an SSH key passphrase prompt.
pub fn prompt_key(prompt: &str) -> Option<String> {
    ssh_prompt_key(prompt).or_else(|| git_https_prompt_key(prompt))
}

/// Scoped prompt key lookup: `GIT_ASKPASS` may only access `http(s)://` credentials,
/// while `SSH_ASKPASS` may only access `ssh-key:` passphrases (preventing a remote SSH
/// server from soliciting saved Git HTTPS credentials via keyboard-interactive prompts).
pub(crate) fn prompt_key_for(source: crate::askpass::AskpassSource, prompt: &str) -> Option<String> {
    match source {
        crate::askpass::AskpassSource::Git => git_https_prompt_key(prompt),
        crate::askpass::AskpassSource::Ssh => ssh_prompt_key(prompt),
    }
}

fn ssh_prompt_key(prompt: &str) -> Option<String> {
    let prompt = prompt.trim_end_matches(' ');
    key_file(prompt).map(|key| format!("{SSH_KEY}{key}"))
}

fn git_https_prompt_key(prompt: &str) -> Option<String> {
    let prompt = prompt.trim_end_matches(' ');
    let quoted =
        prompt.strip_prefix("Username for '").or_else(|| prompt.strip_prefix("Password for '"))?.strip_suffix("':")?;
    if quoted.contains('\'') || quoted.chars().any(char::is_control) {
        return None;
    }
    let (scheme, rest) = quoted.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let authority = rest.split('/').next()?;
    // `user@host` (possibly with a password): keep the host part only.
    let host = authority.rsplit('@').next()?;
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host}"))
}

/// The user name embedded in a password prompt (`https://user@host`), if any.
/// Git URL-encodes it (`%40` for `@`), which a lookup must match.
/// Key of a saved SSH private key passphrase: this prefix and the key file's path.
pub const SSH_KEY: &str = "ssh-key:";

/// The key file of `ssh`'s passphrase prompt (`Enter passphrase for key '<path>':`, also asked
/// again after a wrong one as `Bad passphrase, try again for <path>:`).
fn key_file(prompt: &str) -> Option<&str> {
    let path = match prompt.strip_prefix("Bad passphrase, try again for ") {
        Some(rest) => rest.strip_suffix(':')?,
        None => prompt
            .strip_prefix("Enter passphrase for key '")
            .or_else(|| prompt.strip_prefix("Enter passphrase for '"))?
            .strip_suffix("':")?,
    };
    (!path.is_empty() && !path.contains('\'') && !path.chars().any(char::is_control)).then_some(path)
}

/// `ssh` asking again: the passphrase it was just given (possibly the saved one) was wrong.
fn is_retry(prompt: &str) -> bool {
    prompt.starts_with("Bad passphrase")
}

fn prompt_user(prompt: &str) -> Option<String> {
    let quoted = prompt.split('\'').nth(1)?;
    let authority = quoted.split_once("://")?.1.split('/').next()?;
    let (user, _) = authority.rsplit_once('@')?;
    let user = user.split(':').next()?;
    (!user.is_empty()).then(|| user.to_owned())
}

/// `stderr` of a failed git command says the stored credential was rejected.
fn is_auth_failure(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    s.contains("authentication failed")
        || s.contains("authentication unsuccessful")
        || s.contains("invalid username or password")
        || s.contains("access denied")
        || s.contains("authorization failed")
        || s.contains("could not read username")
        || s.contains("could not read password")
        || s.contains("the requested url returned error: 403")
        || s.contains("the requested url returned error: 401")
        // ssh, after every key and passphrase it was given.
        || s.contains("permission denied (publickey")
}

impl GitCredentials {
    /// The stored credential for `key` (`scheme://host[:port]`).
    pub fn credential(&self, key: &str) -> Option<GitCredential> {
        let raw = self.saved.get(key)?;
        let (user, secret) = raw.split_once('\n')?;
        Some(GitCredential { user: user.to_owned(), secret: secret.to_owned() })
    }

    /// What to do with a git HTTPS `prompt`: answer it from the store or show
    /// the dialog.
    /// `None`: not a git HTTPS credential prompt.
    pub fn lookup(&self, prompt: &str) -> Option<GitAnswer> {
        let key = prompt_key(prompt)?;
        let wants_user = prompt.to_ascii_lowercase().starts_with("username");
        match self.credential(&key) {
            Some(c) => {
                // The password prompt carries the user name git will send: a
                // mismatch means the stored entry belongs to another account.
                let answer = if wants_user {
                    Some(c.user)
                } else {
                    prompt_user(prompt).is_none_or(|u| u == c.user).then_some(c.secret)
                };
                Some(answer.map_or(GitAnswer::PromptNew, GitAnswer::Auto))
            }
            None => Some(GitAnswer::PromptNew),
        }
    }

    /// The stored answer to `prompt`; `None` falls through to the UI prompt.
    /// Only a consumed *password* marks `key` as used — a stored user name
    /// alone proves nothing about the credential's validity.
    pub fn answer_saved(&self, command_id: u64, prompt: &str) -> Option<String> {
        let key = prompt_key(prompt)?;
        self.answer_saved_with_key(command_id, prompt, key)
    }

    /// Scoped version of [`Self::answer_saved`] that restricts `GIT_ASKPASS` to HTTPS
    /// credentials and `SSH_ASKPASS` to SSH private-key passphrases.
    pub(crate) fn answer_saved_for(
        &self,
        source: crate::askpass::AskpassSource,
        command_id: u64,
        prompt: &str,
    ) -> Option<String> {
        let key = prompt_key_for(source, prompt)?;
        self.answer_saved_with_key(command_id, prompt, key)
    }

    fn answer_saved_with_key(&self, command_id: u64, prompt: &str, key: String) -> Option<String> {
        if is_retry(prompt) {
            return None;
        }
        let mut sessions = self.sessions.lock();
        let credential = self.credential(&key)?;
        if prompt.to_ascii_lowercase().starts_with("username") {
            return Some(credential.user);
        }
        if prompt_user(prompt).is_some_and(|user| user != credential.user) {
            return None;
        }
        let answer = credential.secret.clone();
        sessions.entry(command_id).or_default().used.insert(key, credential);
        Some(answer)
    }

    /// The user's `answer` to `prompt`, remembered when the current git command
    /// succeeds (`remember` = the dialog's "Remember" checkbox). Records the
    /// key only for pending saves: a re-typed answer does not consume the
    /// stored credential, so an auth failure must not delete it.
    pub fn answered(&self, command_id: u64, prompt: &str, answer: &str, remember: bool) {
        if let Some(key) = prompt_key(prompt) {
            self.answered_with_key(command_id, prompt, key, answer, remember);
        }
    }

    pub(crate) fn answered_for(
        &self,
        source: crate::askpass::AskpassSource,
        command_id: u64,
        prompt: &str,
        answer: &str,
        remember: bool,
    ) {
        if let Some(key) = prompt_key_for(source, prompt) {
            self.answered_with_key(command_id, prompt, key, answer, remember);
        }
    }

    fn answered_with_key(&self, command_id: u64, prompt: &str, key: String, answer: &str, remember: bool) {
        if !remember {
            return;
        }
        let mut sessions = self.sessions.lock();
        let s = sessions.entry(command_id).or_default();
        let wants_user = prompt.to_ascii_lowercase().starts_with("username");
        let entry = s.pending.entry(key).or_insert(GitCredential { user: String::new(), secret: String::new() });
        if wants_user {
            entry.user = answer.to_owned();
        } else {
            entry.secret = answer.to_owned();
            // The password prompt carries the user name git will send.
            if entry.user.is_empty()
                && let Some(u) = prompt_user(prompt)
            {
                entry.user = u;
            }
        }
    }

    /// Called when a git child process exits: on success, writes the remembered
    /// credentials and marks used ones as verified; on an authentication
    /// failure, forgets every credential the command consumed so the next run
    /// asks again instead of looping on a wrong password.
    pub fn command_finished(&self, command_id: u64, success: bool, stderr: &str) {
        let mut sessions = self.sessions.lock();
        let Some(session) = sessions.remove(&command_id) else { return };
        if success {
            for (key, c) in session.pending {
                if c.secret.is_empty() {
                    continue; // a lone user name is not a credential
                }
                if let Err(e) = self.saved.set(&key, &format!("{}\n{}", c.user, c.secret)) {
                    tracing::warn!("git credentials: {}", e.message);
                }
            }
        } else if is_auth_failure(stderr) {
            // `used` holds exactly the keys whose stored password was sent.
            for (key, used) in session.used {
                if self.credential(&key).as_ref() == Some(&used) {
                    self.saved.delete(&key);
                }
            }
        }
    }

    /// Settings › Git: `scheme://host[:port]` entries with a saved credential.
    pub fn list(&self) -> Vec<String> {
        self.saved.keys()
    }

    /// Forgets the credential of `key` (Settings › Git › Clear, or a remote edit).
    pub fn forget(&self, key: &str) {
        self.saved.delete(key);
    }
}

