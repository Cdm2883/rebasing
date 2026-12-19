use crate::{Repo, cli, execution_allowed};
use gix::lock::{self, acquire::Fail};
use ide_core::{CancellationToken, IdeError, IdeResult, error::ErrorKind};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GitSigningConfig {
    pub format: String,
    pub enabled: bool,
    pub key: Option<String>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GpgSigningKey {
    pub fingerprint: String,
    pub user_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GitSigningEdit {
    pub enabled: Option<bool>,
    pub key: Option<String>,
    /// `openpgp` or `ssh`.
    pub format: Option<String>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SshSigningKey {
    /// The `user.signingkey` value: a public key file path, or `key::` and the key itself.
    pub key: String,
    pub comment: Option<String>,
    /// ssh-agent holds this key, so signing with it needs no passphrase prompt.
    pub in_agent: bool,
}

impl Repo {
    pub fn signing_config(&self) -> IdeResult<GitSigningConfig> {
        Ok(GitSigningConfig {
            format: self.config_get("gpg.format")?.unwrap_or_else(|| "openpgp".into()),
            enabled: self.config_get_bool("commit.gpgsign")?.unwrap_or_default(),
            key: self.config_get("user.signingkey")?.filter(|key| !key.is_empty()),
        })
    }

    pub fn gpg_signing_keys(&self, cancel: &CancellationToken) -> IdeResult<Vec<GpgSigningKey>> {
        let _scope = self.execution_scope();
        self.require_editable()?;
        let program = gpg_program(self.root(), cancel)?;
        let mut cmd = Command::new(&program);
        cmd.current_dir(self.root()).args(["--batch", "--no-tty", "--with-colons", "--list-secret-keys"]);
        ide_core::process::prepare(&mut cmd);
        let out = cli::capture_command(cmd, None, cancel, 4 << 20, "GnuPG")?;
        if out.code != Some(0) {
            return Err(IdeError::unavailable(format!(
                "Could not list OpenPGP signing keys ({}): {}",
                program.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(parse_keys(&out.stdout_str()))
    }

    /// Keys ssh-agent holds, then the public key files in `~/.ssh`.
    pub fn ssh_signing_keys(&self, cancel: &CancellationToken) -> IdeResult<Vec<SshSigningKey>> {
        let _scope = self.execution_scope();
        self.require_editable()?;
        let mut cmd = Command::new("ssh-add");
        cmd.current_dir(self.root()).arg("-L");
        ide_core::process::prepare(&mut cmd);
        // ssh-add exits 1 without identities and 2 without an agent; both just mean no agent keys.
        let agent = cli::capture_command(cmd, None, cancel, 1 << 20, "ssh-add")
            .ok()
            .filter(|out| out.code == Some(0))
            .map(|out| out.stdout_str())
            .unwrap_or_default();
        let mut files = Vec::new();
        if let Some(dir) = gix::path::env::home_dir().map(|home| home.join(".ssh"))
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            for path in entries.flatten().map(|entry| entry.path()) {
                if path.extension().is_some_and(|ext| ext == "pub")
                    && let (Some(path), Ok(text)) = (path.to_str(), std::fs::read_to_string(&path))
                {
                    files.push((path.to_owned(), text));
                }
            }
        }
        files.sort();
        Ok(ssh_keys(&agent, &files))
    }

    pub fn edit_signing(&self, edit: GitSigningEdit) -> IdeResult<()> {
        let _scope = self.execution_scope();
        let current = self.require_editable()?;
        if edit.enabled.is_none() && edit.key.is_none() && edit.format.is_none() {
            return Ok(());
        }
        let format = edit.format.as_deref().unwrap_or(&current);
        if !matches!(format, "openpgp" | "ssh") {
            return Err(IdeError::invalid("unsupported signing format"));
        }
        if let Some(key) = edit.key.as_deref() {
            if format == "openpgp" && !valid_fingerprint(key) {
                return Err(IdeError::invalid("invalid OpenPGP fingerprint"));
            }
            if format == "ssh" && (key.trim().is_empty() || key.chars().any(char::is_control)) {
                return Err(IdeError::invalid("invalid SSH signing key"));
            }
        }
        let config = self.metadata_dirs()?[1].join("config");
        let mut lock = lock::File::acquire(&config, Fail::Immediately, None, 0, Some(&lock::acquire::resolve_symlink))
            .map_err(|error| IdeError::new(ErrorKind::Io, error.to_string()))?;

        // Let Git rewrite both values, holding its normal config lock until both edits succeed.
        let mut original = std::fs::File::open(&config)?;
        let mut staged = tempfile::NamedTempFile::new_in(config.parent().expect("repository config directory"))?;
        io::copy(&mut original, &mut staged)?;
        let enabled = edit.enabled.map(|enabled| if enabled { "true" } else { "false" });
        for (name, value) in [
            ("gpg.format", edit.format.as_deref()),
            ("commit.gpgsign", enabled),
            ("user.signingkey", edit.key.as_deref()),
        ] {
            if let Some(value) = value {
                cli::run(
                    self.root(),
                    &[
                        "config",
                        "--file",
                        staged.path().to_str().ok_or_else(|| IdeError::invalid("non-UTF-8 Git config path"))?,
                        "--replace-all",
                        "--",
                        name,
                        value,
                    ],
                    None,
                )?;
            }
        }
        // A new format without a new key: the old key belongs to the other format.
        if edit.format.as_deref().is_some_and(|format| format != current) && edit.key.is_none() {
            let path = staged.path().to_str().ok_or_else(|| IdeError::invalid("non-UTF-8 Git config path"))?;
            let args = ["config", "--file", path, "--unset-all", "user.signingkey"];
            let out = cli::run_cancellable_raw(self.root(), &args, &CancellationToken::default())?;
            // 5: the key was not set in this file.
            if !matches!(out.code, Some(0 | 5)) {
                return Err(cli::failure(&args, &out.stderr, &out.stdout, out.code));
            }
        }
        // Git's config writer replaces the staging file, so reopen its final path.
        let mut updated = std::fs::File::open(staged.path())?;
        lock.with_mut(|file| {
            io::copy(&mut updated, file)?;
            file.set_permissions(original.metadata()?.permissions())
        })?;
        drop(original);
        lock.commit().map_err(|error| IdeError::new(ErrorKind::Io, error.to_string()))?;
        Ok(())
    }

    /// The repository's signing format, when the IDE can edit it (OpenPGP or SSH).
    fn require_editable(&self) -> IdeResult<String> {
        if !execution_allowed() {
            return Err(IdeError::unavailable("Git signing configuration requires a trusted project"));
        }
        let format = self.config_get("gpg.format")?.unwrap_or_else(|| "openpgp".into());
        if !matches!(format.as_str(), "openpgp" | "ssh") {
            return Err(IdeError::invalid("the repository uses a signing format other than OpenPGP or SSH"));
        }
        Ok(format)
    }
}

fn gpg_program(root: &Path, cancel: &CancellationToken) -> IdeResult<PathBuf> {
    let args = ["config", "--null", "--get-regexp", r"^gpg\.(openpgp\.)?program$"];
    let out = cli::run_cancellable_raw(root, &args, cancel)?;
    let program = match out.code {
        Some(0) => {
            let config = out.stdout_str();
            let (_, program) = config
                .split_terminator('\0')
                .next_back()
                .and_then(|entry| entry.split_once('\n'))
                .filter(|(_, program)| !program.is_empty())
                .ok_or_else(|| IdeError::invalid("invalid OpenPGP signing program"))?;
            PathBuf::from(program)
        }
        Some(1) if out.stderr.is_empty() => PathBuf::from("gpg"),
        _ => return Err(cli::failure(&args, &out.stderr, &out.stdout, out.code)),
    };
    if cfg!(windows)
        && (program.as_os_str().eq_ignore_ascii_case("gpg") || program.as_os_str().eq_ignore_ascii_case("gpg.exe"))
    {
        let exec_path = cli::run_cancellable(root, &["--exec-path"], cancel)?.stdout_str();
        let bundled = Path::new(exec_path.trim()).join("../../../usr/bin/gpg.exe");
        if let Ok(path) = dunce::canonicalize(bundled) {
            return Ok(path);
        }
    }
    Ok(if program.is_relative() && program.components().count() > 1 { root.join(program) } else { program })
}

/// `agent` is `ssh-add -L` output; `files` are `(path, contents)` of public key files.
/// A file whose key the agent holds replaces that agent entry.
fn ssh_keys(agent: &str, files: &[(String, String)]) -> Vec<SshSigningKey> {
    // "<type> <base64> [comment]": the first two fields identify the key.
    let split = |line: &str| {
        let mut parts = line.trim().splitn(3, ' ');
        let id = parts.next().zip(parts.next()).map(|(kind, blob)| format!("{kind} {blob}"));
        id.map(|id| (id, parts.next().map(str::trim).filter(|c| !c.is_empty()).map(str::to_owned)))
    };
    let agent: Vec<_> = agent.lines().filter_map(split).collect();
    let files: Vec<_> = files
        .iter()
        .filter_map(|(path, text)| {
            let (id, comment) = text.lines().find(|line| !line.trim().is_empty()).and_then(split)?;
            Some((id, SshSigningKey { key: path.clone(), comment, in_agent: false }))
        })
        .collect();
    let mut keys: Vec<_> = agent
        .iter()
        .filter(|(id, _)| !files.iter().any(|(file, _)| file == id))
        .map(|(id, comment)| SshSigningKey { key: format!("key::{id}"), comment: comment.clone(), in_agent: true })
        .collect();
    for (id, mut key) in files {
        key.in_agent = agent.iter().any(|(held, _)| *held == id);
        keys.push(key);
    }
    // Keys the agent holds first: they sign without a passphrase prompt.
    keys.sort_by_key(|key| !key.in_agent);
    keys
}

fn valid_fingerprint(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn parse_keys(output: &str) -> Vec<GpgSigningKey> {
    let mut keys = Vec::new();
    let mut pending = None;
    let mut follows_primary = false;
    for record in output.lines() {
        let fields: Vec<_> = record.split(':').collect();
        match fields.first().copied() {
            Some("sec") => {
                if let Some(key) = pending.take() {
                    keys.push(key);
                }
                follows_primary = !matches!(fields.get(1), Some(&("r" | "e" | "i" | "d")))
                    && fields.get(11).is_some_and(|caps| caps.contains('S') && !caps.contains('D'));
            }
            Some("fpr") if follows_primary => {
                follows_primary = false;
                if let Some(fingerprint) = fields.get(9).filter(|value| valid_fingerprint(value)) {
                    pending = Some(GpgSigningKey { fingerprint: fingerprint.to_string(), user_id: None });
                }
            }
            Some("uid") => {
                if let Some(key) = pending.as_mut().filter(|key| key.user_id.is_none()) {
                    key.user_id = fields.get(9).map(|value| decode_user_id(value));
                }
            }
            _ => {}
        }
    }
    keys.extend(pending);
    keys
}

fn decode_user_id(value: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = value.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if let [b'\\', b'x', high, low, remaining @ ..] = rest
            && let (Some(high), Some(low)) = (char::from(*high).to_digit(16), char::from(*low).to_digit(16))
        {
            bytes.push((high * 16 + low) as u8);
            rest = remaining;
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

