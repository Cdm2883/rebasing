//! The environment child processes get beyond this process's own: the login shell's as
//! re-read by Reload Environment, and each trusted project's direnv `.envrc`
//! ([`crate::direnv`]).
//!
//! The first reaches every child through `ide_core::process::set_shell_env`, a project's
//! direnv environment the children started inside it (`ide_core::project_env`): git, build
//! tools and everything else spawn through `ide_core::process::prepare` / `host_env`.

use ide_core::{CancellationToken, IdeError, IdeResult, SharedSink};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

type Changes = Vec<(OsString, Option<OsString>)>;

/// Kept for clients that still send it: lifecycle commands of a dev container.
pub const LIFECYCLE_DONE_ENV: &str = "OPENIDEA_LIFECYCLE_DONE";

/// What Reload Environment changed.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EnvReloaded {
    /// Names of the variables new child processes now get differently (added, changed or removed).
    pub changed: Vec<String>,
    /// Unused: dev containers are no longer part of the host.
    pub devcontainer: Option<String>,
    /// Whether the login shell was read (it isn't on Windows).
    pub shell_read: bool,
}

#[derive(Default)]
struct State {
    /// The login shell's environment when this process started (before the first reload).
    baseline: Option<Vec<(OsString, OsString)>>,
    /// The login shell's changes since this process started (Reload Environment).
    login: Changes,
}

/// Project roots whose direnv environment is loaded or loading, with the load that owns
/// each (a generation) and what stops it.
type DirenvLoads = Arc<Mutex<std::collections::HashMap<PathBuf, (u64, CancellationToken)>>>;

pub struct Environment {
    data_dir: PathBuf,
    state: Mutex<State>,
    cancel: CancellationToken,
    direnv: DirenvLoads,
    /// "direnv is not installed" is said once per process.
    direnv_hinted: AtomicBool,
}

impl Environment {
    pub(crate) fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            state: Mutex::default(),
            cancel: CancellationToken::new(),
            direnv: DirenvLoads::default(),
            direnv_hinted: AtomicBool::new(false),
        }
    }

    /// Kept for callers that used to ask whether the host is a remote server.
    pub fn is_remote(&self) -> bool {
        false
    }

    /// A trusted project at `root` opened or became trusted: loads its direnv environment in
    /// the background, unless another window of it already did.
    pub(crate) fn direnv_opened(&self, root: &Path, sink: &SharedSink) {
        if !self.direnv.lock().contains_key(root) {
            self.load_direnv(root, sink, true);
        }
    }

    /// The project at `root` closed in its last window, or is no longer trusted.
    pub(crate) fn direnv_closed(&self, root: &Path) {
        if let Some((_, cancel)) = self.direnv.lock().remove(root) {
            cancel.cancel();
        }
        ide_core::project_env::remove(root);
    }

    /// (Re)loads `root`'s direnv environment, replacing a load still running; on this thread
    /// unless `background`. Without an `.envrc` the project has none.
    fn load_direnv(&self, root: &Path, sink: &SharedSink, background: bool) {
        static GENERATION: AtomicU64 = AtomicU64::new(0);
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        let cancel = self.cancel.child_token();
        {
            let mut loads = self.direnv.lock();
            if let Some((_, previous)) = loads.insert(root.to_path_buf(), (generation, cancel.clone())) {
                previous.cancel();
            }
            if !crate::direnv::has_envrc(root) {
                ide_core::project_env::remove(root);
                return;
            }
            ide_core::project_env::begin_loading(root);
        }
        let program = crate::direnv::program();
        let hint = program.is_none() && !self.direnv_hinted.swap(true, Ordering::AcqRel);
        let (loads, dir, sink) = (self.direnv.clone(), root.to_path_buf(), sink.clone());
        let run = move || {
            let current = |apply: &dyn Fn()| {
                let loads = loads.lock();
                if loads.get(&dir).is_some_and(|(g, _)| *g == generation) {
                    apply();
                }
            };
            crate::direnv::load(&dir, program.as_deref(), &sink, &cancel, crate::direnv::TIMEOUT, hint, &current);
        };
        if !background {
            run();
        } else if let Err(e) = std::thread::Builder::new().name("openidea-direnv".into()).spawn(run) {
            tracing::warn!("direnv: {e}");
            ide_core::project_env::settle(root);
        }
    }

    pub(crate) fn shutdown(&self) {
        self.cancel.cancel();
    }

    fn publish(&self) {
        let state = self.state.lock();
        ide_core::process::set_env_overlay(state.login.clone());
    }

    /// Reload Environment: reads the login shell again and loads `root`'s direnv environment
    /// again (`root`, a trusted project). Blocking (it runs the shell and direnv); children
    /// already running keep their environment.
    /// `follow` updates what derives from it before the changes are listed.
    pub fn reload(&self, root: Option<&Path>, sink: &SharedSink, follow: impl FnOnce()) -> IdeResult<EnvReloaded> {
        let vars = || -> Vec<_> {
            match root {
                Some(root) => ide_core::process::host_vars_in(root).collect(),
                None => ide_core::process::host_vars().collect(),
            }
        };
        let before = vars();
        let fresh = crate::shell_env::read_login_env_now().map_err(IdeError::unavailable)?;
        let shell_read = fresh.is_some();
        if let Some(fresh) = fresh {
            let old = {
                let mut state = self.state.lock();
                let baseline = state
                    .baseline
                    .get_or_insert_with(|| ide_core::process::login_env().map(|v| v.to_vec()).unwrap_or_default());
                baseline.clone()
            };
            let login = login_changes(&|k| std::env::var_os(k), &old, &fresh, &|path| {
                path_with_version_shims(path)
            });
            ide_core::process::set_shell_env(fresh);
            self.state.lock().login = login;
        }
        self.publish();
        if let Some(root) = root {
            self.load_direnv(root, sink, false);
        }
        follow();
        let after = vars();
        Ok(EnvReloaded { changed: changed_names(&before, &after), devcontainer: None, shell_read })
    }

    /// The directory this environment keeps managed data in.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }
}

fn path_with_version_shims(path: &OsStr) -> OsString {
    ide_core::version_managers::path_with_shims(&ide_core::version_managers::managers(), path)
}

/// What children need on top of this process's environment (`process`) to see the login
/// shell's `fresh` one: changed and new variables, and those `old` (the shell at startup)
/// had that it no longer sets, when this process took them from it. `PATH` gets the version
/// managers' shims as at startup.
fn login_changes(
    process: &dyn Fn(&OsStr) -> Option<OsString>,
    old: &[(OsString, OsString)],
    fresh: &[(OsString, OsString)],
    with_tools: &dyn Fn(&OsStr) -> OsString,
) -> Changes {
    let effective = |k: &OsStr, v: &OsStr| if k == "PATH" { with_tools(v) } else { v.to_owned() };
    let mut out = Changes::new();
    for (k, v) in fresh {
        let v = effective(k, v);
        if process(k).as_ref() != Some(&v) {
            out.push((k.clone(), Some(v)));
        }
    }
    for (k, v) in old {
        if !fresh.iter().any(|(f, _)| f == k) && process(k) == Some(effective(k, v)) {
            out.push((k.clone(), None));
        }
    }
    out
}

fn changed_names(before: &[(OsString, OsString)], after: &[(OsString, OsString)]) -> Vec<String> {
    let get = |vars: &[(OsString, OsString)], k: &OsString| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let names: BTreeSet<&OsString> = before.iter().chain(after).map(|(k, _)| k).collect();
    names.into_iter().filter(|k| get(before, k) != get(after, k)).map(|k| k.to_string_lossy().into_owned()).collect()
}

/// Runs `argv` in `root` with the children's environment, its stdout and stderr line by line
/// to `on_line`; `Err` says how it failed.
pub(crate) fn run_argv(
    argv: &[String],
    root: &Path,
    cancel: &CancellationToken,
    on_line: &dyn Fn(String),
) -> Result<(), String> {
    let (program, args) = argv.split_first().ok_or("empty command")?;
    let mut command = Command::new(program);
    command.args(args);
    run_command(command, root, cancel, None, on_line)
}

pub(crate) fn run_command(
    mut command: Command,
    root: &Path,
    cancel: &CancellationToken,
    timeout: Option<Duration>,
    mut on_line: impl FnMut(String),
) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let program = command.get_program().to_string_lossy().into_owned();
    command.current_dir(root).envs(ide_core::process::shell_env());
    ide_core::process::prepare_tool(&mut command, Some(cancel))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let mut child =
        ide_core::process::own_group(&mut command).spawn().map_err(|e| format!("cannot start {program}: {e}"))?;
    let started = Instant::now();
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(64);
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
        child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
    ];
    for pipe in pipes.into_iter().flatten() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).split(b'\n').map_while(Result::ok) {
                let line = ide_core::output_encoding::decode_tool_output(&line).trim_end_matches('\r').to_owned();
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let status = loop {
        if cancel.is_cancelled() {
            ide_core::process::kill_tree(&mut child);
            return Err("cancelled".into());
        }
        if timeout.is_some_and(|duration| started.elapsed() >= duration) {
            ide_core::process::kill_tree(&mut child);
            return Err("timed out".into());
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => on_line(line),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(Duration::from_millis(50)),
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            let deadline = Instant::now() + Duration::from_secs(1);
            while let Ok(line) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                on_line(line);
            }
            break status;
        }
    };
    match status.code() {
        Some(0) => Ok(()),
        Some(code) => Err(format!("exited with code {code}")),
        None => Err("terminated by a signal".into()),
    }
}

