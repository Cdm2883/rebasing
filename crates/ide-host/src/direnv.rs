//! The project's direnv environment: when the project root has an `.envrc`, `direnv export
//! json` runs there and every child started in the project gets what it exports
//! ([`ide_core::project_env`]): terminals, runs, language servers (which wait for it), build
//! tools and debuggers, locally and on a remote host alike. An `.envrc` with `use flake`
//! loads a Nix flake's devshell this way.
//!
//! `.envrc` is project code: it runs in trusted projects only, and only once the user
//! allowed it with `direnv allow`, which the IDE never does for them.

use ide_core::event::DirenvStatus;
use ide_core::{CancellationToken, IdeEvent, SharedSink, TaskId};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

pub(crate) const ENVRC: &str = ".envrc";

/// Files in the project root whose change offers a reload: the `.envrc` and the flake
/// `use flake` evaluates.
const WATCHED: [&str; 3] = [ENVRC, "flake.nix", "flake.lock"];

/// A cold `use flake` builds or downloads the devshell: minutes, not seconds.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Output lines kept for a failure's notification.
const TAIL_LINES: usize = 12;

pub(crate) type Changes = Vec<(OsString, Option<OsString>)>;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The user hasn't allowed this `.envrc` (`direnv allow`).
    Blocked,
    Failed(String),
    Cancelled,
}

pub(crate) fn has_envrc(root: &Path) -> bool {
    root.join(ENVRC).is_file()
}

/// `direnv` on the IDE's search path.
pub(crate) fn program() -> Option<PathBuf> {
    ide_core::process::find_executable("direnv", &ide_core::tool_path::search_path())
}

/// The watched file among `paths` (changed or removed below `root`), when the project has an
/// `.envrc` or just lost it: what a reload would pick up.
pub(crate) fn reload_offer<'a>(root: &Path, paths: impl IntoIterator<Item = &'a PathBuf>) -> Option<String> {
    let file = paths
        .into_iter()
        .filter(|p| p.parent() == Some(root))
        .filter_map(|p| p.file_name()?.to_str())
        .find(|name| WATCHED.contains(name))?;
    (file == ENVRC || has_envrc(root)).then(|| file.to_owned())
}

/// Runs `program export json` in `root` from the environment children outside any project
/// get (not the project's last one: a reload must not see its own result), reporting
/// direnv's progress lines to `on_line`. Gives up after `timeout` or once `cancel` fires,
/// stopping what direnv started (`nix`) too.
pub(crate) fn export(
    program: &Path,
    root: &Path,
    timeout: Duration,
    cancel: &CancellationToken,
    on_line: &dyn Fn(&str),
) -> Result<Changes, Failure> {
    let mut cmd = Command::new(program);
    ide_core::process::prepare(ide_core::process::own_group(&mut cmd));
    let mut child = cmd
        .args(["export", "json"])
        .current_dir(root)
        .env_clear()
        .envs(ide_core::process::host_vars())
        .envs(ide_core::process::shell_env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Failure::Failed(format!("cannot start {}: {e}", program.display())))?;
    let mut stdout = child.stdout.take().expect("piped");
    let out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).map(|_| buf)
    });
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let stderr = child.stderr.take().expect("piped");
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
            let line = ide_core::output_encoding::decode_tool_output(&line).trim_end_matches('\r').to_owned();
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + timeout;
    let mut tail: Vec<String> = Vec::new();
    let mut keep = |line: String| {
        on_line(&line);
        tail.push(line);
        let excess = tail.len().saturating_sub(TAIL_LINES);
        tail.drain(..excess);
    };
    loop {
        if cancel.is_cancelled() {
            ide_core::process::kill_tree(&mut child);
            return Err(Failure::Cancelled);
        }
        if Instant::now() > deadline {
            ide_core::process::kill_tree(&mut child);
            return Err(Failure::Failed(format!(
                "direnv did not finish within {} minutes.\n\n{}",
                timeout.as_secs() / 60,
                tail.join("\n")
            )));
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => keep(line),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait().map_err(|e| Failure::Failed(e.to_string()))?;
    let stdout = out.join().ok().and_then(Result::ok).unwrap_or_default();
    if tail.iter().any(|l| l.contains("is blocked") || l.contains("is not allowed")) {
        return Err(Failure::Blocked);
    }
    if !status.success() {
        let tail = tail.join("\n");
        return Err(Failure::Failed(if tail.is_empty() { format!("direnv exited with {status}") } else { tail }));
    }
    parse(&stdout).map_err(Failure::Failed)
}

/// `direnv export json`'s output: the variables to set, `null` for those to unset; nothing
/// when there is nothing to change.
fn parse(stdout: &[u8]) -> Result<Changes, String> {
    if stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Changes::new());
    }
    let vars: BTreeMap<String, Option<String>> =
        serde_json::from_slice(stdout).map_err(|e| format!("unexpected output from direnv: {e}"))?;
    Ok(vars.into_iter().map(|(k, v)| (k.into(), v.map(Into::into))).collect())
}

/// Loads `root`'s environment with `program` (`None`: direnv isn't installed) into
/// [`ide_core::project_env`], as a cancellable background task; what went wrong is a
/// [`IdeEvent::Direnv`]. `current` says whether this load still owns `root` (not closed or
/// superseded by a newer one meanwhile) and is checked again before anything is applied.
pub(crate) fn load(
    root: &Path,
    program: Option<&Path>,
    sink: &SharedSink,
    cancel: &CancellationToken,
    timeout: Duration,
    hint_missing: bool,
    current: &dyn Fn(&dyn Fn()),
) {
    let report = |status: DirenvStatus| sink.emit(IdeEvent::Direnv { root: root.to_path_buf().into(), status });
    let Some(program) = program else {
        current(&|| ide_core::project_env::settle(root));
        if hint_missing {
            report(DirenvStatus::NotInstalled);
        }
        return;
    };
    let task = TaskId::next();
    let _cancel_handle = ide_core::task::on_cancel(task, {
        let cancel = cancel.clone();
        move || cancel.cancel()
    });
    let progress = |message: Option<String>, done: bool| {
        sink.emit(IdeEvent::Task {
            id: task,
            title: "Loading the direnv environment".into(),
            message,
            fraction: None,
            done,
            cancellable: !done,
        });
    };
    progress(Some(format!("{} export json", program.display())), false);
    let result = export(program, root, timeout, cancel, &|line| progress(Some(line.to_owned()), false));
    progress(None, true);
    match result {
        Ok(changes) => {
            tracing::info!("direnv: {} variables for {}", changes.len(), root.display());
            current(&|| ide_core::project_env::set(root, changes.clone()));
        }
        Err(Failure::Blocked) => {
            // As in a shell: a blocked `.envrc` isn't loaded.
            current(&|| ide_core::project_env::set(root, Changes::new()));
            report(DirenvStatus::Blocked);
        }
        Err(Failure::Failed(message)) => {
            tracing::warn!("direnv in {}: {message}", root.display());
            current(&|| ide_core::project_env::settle(root));
            report(DirenvStatus::Failed { message });
        }
        // Closed or superseded (that one settles), or stopped from the task list.
        Err(Failure::Cancelled) => current(&|| ide_core::project_env::settle(root)),
    }
}
