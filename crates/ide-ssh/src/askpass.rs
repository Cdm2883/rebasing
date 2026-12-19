//! Credential prompts of child processes (`ssh`, `git`) answered by the UI.
//!
//! The app's own executable doubles as the `SSH_ASKPASS` / `GIT_ASKPASS`
//! program: started with [`PORT_ENV`] set, it sends the prompt to the
//! [`AskpassServer`] on 127.0.0.1 and prints the answer ([`run_helper`]).

use ide_core::process::ASKPASS_SILENT_ENV;
use ide_core::{IdeError, IdeResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

pub const PORT_ENV: &str = ide_core::process::ASKPASS_PORT_ENV;
pub const COMMAND_ENV: &str = "OPENIDEA_GIT_COMMAND_ID";
pub const TOKEN_ENV: &str = "OPENIDEA_ASKPASS_TOKEN";
/// An unanswered prompt fails after this long.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);

pub use ide_core::event::AskpassKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskpassPrompt {
    pub id: u64,
    pub prompt: String,
    pub kind: AskpassKind,
    pub remember: bool,
}

pub fn classify(prompt: &str) -> AskpassKind {
    let p = prompt.to_ascii_lowercase();
    if p.contains("(yes/no") || p.contains("continue connecting") {
        AskpassKind::Confirm
    } else if p.starts_with("username") {
        AskpassKind::Text
    } else {
        AskpassKind::Secret
    }
}

/// Which program invoked the askpass helper: `GIT_ASKPASS` (HTTPS credentials only)
/// or `SSH_ASKPASS` (local SSH private-key passphrases only).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskpassSource {
    Git,
    #[default]
    Ssh,
}

/// Whether the UI's credential dialog should offer to remember the answer.
pub fn remembers(prompt: &str) -> bool {
    crate::git_creds::prompt_key(prompt).is_some() && classify(prompt) == AskpassKind::Secret
}

pub(crate) fn remembers_for(source: AskpassSource, prompt: &str) -> bool {
    crate::git_creds::prompt_key_for(source, prompt).is_some() && classify(prompt) == AskpassKind::Secret
}

#[derive(Serialize, Deserialize)]
struct Request {
    #[serde(default)]
    command_id: Option<u64>,
    #[serde(default)]
    source: AskpassSource,
    #[serde(default)]
    silent: bool,
    token: String,
    prompt: String,
}

#[derive(Serialize, Deserialize)]
struct Response {
    answer: Option<String>,
}

type Pending = Arc<Mutex<HashMap<u64, PendingPrompt>>>;

struct PendingPrompt {
    command_id: Option<u64>,
    source: AskpassSource,
    prompt: String,
    reply: Reply,
}

/// Where an answer goes: a helper process's connection, or this process's own SSH connection.
enum Reply {
    Helper(mpsc::Sender<Option<String>>),
    InProcess(tokio::sync::oneshot::Sender<(Option<String>, bool)>),
}

/// Asks the user `prompt` (offering "Remember" with the flag) for this process's own SSH
/// connections: the answer and whether to remember it, `None` when cancelled.
pub type AuthPrompt = Arc<dyn Fn(String, bool) -> crate::session::PromptAnswer + Send + Sync>;

/// Serves prompts to `on_prompt`; answers come back through [`AskpassServer::answer`].
pub struct AskpassServer {
    port: u16,
    token: String,
    exe: std::path::PathBuf,
    helpers: tempfile::TempDir,
    pending: Pending,
    next: Arc<AtomicU64>,
    on_prompt: Arc<dyn Fn(AskpassPrompt) + Send + Sync>,
}

impl AskpassServer {
    /// Listens on a free local port. `exe` is the helper program (the app itself).
    pub fn start(exe: std::path::PathBuf, on_prompt: Arc<dyn Fn(AskpassPrompt) + Send + Sync>) -> IdeResult<Self> {
        let mut helpers = tempfile::Builder::new();
        helpers.prefix("openidea-askpass-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            helpers.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let helpers = helpers.tempdir()?;
        let git_helper = helpers.path().join("git-askpass");
        std::fs::write(&git_helper, b"#!/bin/sh\nexec \"$OPENIDEA_ASKPASS_EXE\" --openidea-git-askpass \"$1\"\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&git_helper, std::fs::Permissions::from_mode(0o700))?;
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let token = random_token();
        let pending: Pending = Arc::default();
        let next = Arc::new(AtomicU64::new(1));
        let (t, p, n) = (token.clone(), pending.clone(), next.clone());
        let prompts = on_prompt.clone();
        std::thread::Builder::new()
            .name("askpass".into())
            .spawn(move || {
                let next = n;
                for stream in listener.incoming().flatten() {
                    let id = next.fetch_add(1, Ordering::Relaxed);
                    let (t, p, on_prompt) = (t.clone(), p.clone(), on_prompt.clone());
                    let _ = std::thread::Builder::new()
                        .name("askpass-prompt".into())
                        .spawn(move || serve(stream, id, &t, &p, on_prompt.as_ref()));
                }
            })
            .map_err(|e| IdeError::internal(format!("askpass: {e}")))?;
        Ok(Self { port, token, exe, helpers, pending, next, on_prompt: prompts })
    }

    /// Prompts of this process's own SSH connections (an encrypted key's passphrase), shown and
    /// answered like a helper's.
    pub fn prompter(&self) -> AuthPrompt {
        let (pending, next, on_prompt) = (self.pending.clone(), self.next.clone(), self.on_prompt.clone());
        Arc::new(move |prompt: String, remember: bool| {
            let id = next.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = tokio::sync::oneshot::channel();
            pending.lock().insert(
                id,
                PendingPrompt {
                    command_id: None,
                    source: AskpassSource::Ssh,
                    prompt: prompt.clone(),
                    reply: Reply::InProcess(tx),
                },
            );
            on_prompt(AskpassPrompt { id, kind: classify(&prompt), remember, prompt });
            let pending = pending.clone();
            Box::pin(async move {
                let answer = tokio::time::timeout(ANSWER_TIMEOUT, rx).await.ok().and_then(Result::ok);
                pending.lock().remove(&id);
                answer.and_then(|(text, remember)| text.map(|t| (t, remember)))
            })
        })
    }

    /// Answers prompt `id` (`None`: cancelled). `remember` asks the git
    /// credential store to keep the answer once the command succeeds.
    pub fn answer(&self, id: u64, answer: Option<String>, remember: bool) {
        if let Some(p) = self.pending.lock().remove(&id) {
            if let Some(a) = answer.as_deref()
                && let Some(command_id) = p.command_id
                && let Some(store) = crate::git_creds::get()
            {
                store.answered_for(p.source, command_id, &p.prompt, a, remember);
            }
            match p.reply {
                Reply::Helper(tx) => {
                    let _ = tx.send(answer);
                }
                Reply::InProcess(tx) => {
                    let _ = tx.send((answer, remember));
                }
            }
        }
    }

    /// Environment that routes `ssh` / `git` prompts here.
    pub fn env(&self) -> Vec<(String, String)> {
        let exe = self.exe.to_string_lossy().into_owned();
        vec![
            (PORT_ENV.into(), self.port.to_string()),
            (TOKEN_ENV.into(), self.token.clone()),
            ("OPENIDEA_ASKPASS_EXE".into(), exe.clone()),
            ("SSH_ASKPASS".into(), exe),
            ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
            ("GIT_ASKPASS".into(), self.helpers.path().join("git-askpass").to_string_lossy().into_owned()),
        ]
    }
}

fn serve(
    stream: TcpStream,
    id: u64,
    token: &str,
    pending: &Pending,
    on_prompt: &(dyn Fn(AskpassPrompt) + Send + Sync),
) {
    let mut line = String::new();
    // The helper writes its request at once: an idle connection must not hold a thread.
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let Ok(mut reader) = stream.try_clone().map(BufReader::new) else { return };
    // A prompt is a short JSON line: bound what a connection may make us buffer.
    if (&mut reader).take(64 * 1024).read_line(&mut line).is_err() {
        return;
    }
    let Ok(req) = serde_json::from_str::<Request>(&line) else { return };
    let answer = if req.token != token {
        None
    } else {
        let prompt = req.prompt.trim().to_owned();
        // A saved git HTTPS credential answers silently; a rejected one is
        // forgotten by `git_creds::command_finished`, not here (the command
        // may still be running and could retry).
        if let Some(command_id) = req.command_id
            && let Some(store) = crate::git_creds::get()
            && let Some(answer) = store.answer_saved_for(req.source, command_id, &prompt)
        {
            let mut out = stream;
            let _ = writeln!(out, "{}", serde_json::to_string(&Response { answer: Some(answer) }).unwrap_or_default());
            return;
        }
        if req.silent {
            None
        } else {
            let (tx, rx) = mpsc::channel();
            pending.lock().insert(
                id,
                PendingPrompt {
                    command_id: req.command_id,
                    source: req.source,
                    prompt: prompt.clone(),
                    reply: Reply::Helper(tx),
                },
            );
            on_prompt(AskpassPrompt {
                id,
                kind: classify(&prompt),
                remember: req.command_id.is_some() && remembers_for(req.source, &prompt),
                prompt,
            });
            let answer = rx.recv_timeout(ANSWER_TIMEOUT).ok().flatten();
            pending.lock().remove(&id);
            answer
        }
    };
    let mut out = stream;
    let _ = writeln!(out, "{}", serde_json::to_string(&Response { answer }).unwrap_or_default());
}

fn random_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    // Two independently seeded SipHash keys: unpredictable to other local users.
    (0..2)
        .map(|_| {
            let mut h = RandomState::new().build_hasher();
            h.write_u128(
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos(),
            );
            format!("{:016x}", h.finish())
        })
        .collect()
}

/// When started as the askpass helper (by `ssh` / `git`), forwards the prompt
/// (the first argument) and returns the exit code; `None` otherwise.
pub fn run_helper() -> Option<i32> {
    let port: u16 = std::env::var(PORT_ENV).ok()?.parse().ok()?;
    let token = std::env::var(TOKEN_ENV).unwrap_or_default();
    let mut args = std::env::args().skip(1);
    let first = args.next().unwrap_or_else(|| "Password:".into());
    // SSH supplies one prompt argument, including for keyboard-interactive authentication.
    let (source, prompt) = match (first.as_str(), args.next()) {
        ("--openidea-git-askpass", Some(prompt)) => (AskpassSource::Git, prompt),
        _ => (AskpassSource::Ssh, first),
    };
    // Set for git's children, `ssh` included: its key passphrase prompt belongs to that command.
    let command_id = std::env::var(COMMAND_ENV).ok().and_then(|id| id.parse().ok());
    let silent = std::env::var(ASKPASS_SILENT_ENV).is_ok_and(|value| value == "1");
    let ask = || -> std::io::Result<Option<String>> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        writeln!(
            stream,
            "{}",
            serde_json::to_string(&Request { command_id, source, silent, token, prompt }).unwrap_or_default()
        )?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        Ok(serde_json::from_str::<Response>(&line).ok().and_then(|r| r.answer))
    };
    match ask() {
        Ok(Some(answer)) => {
            println!("{answer}");
            Some(0)
        }
        _ => Some(1),
    }
}

