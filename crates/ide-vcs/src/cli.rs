//! Thin wrapper around the `git` executable used for every mutating operation.

use ide_core::process::{own_group, terminate_tree};
use ide_core::{CancellationToken, IdeError, IdeResult};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a cancelled git's process group (remote helpers, `ssh`, credential helpers) gets
/// to exit on `SIGTERM` before `SIGKILL`: git removes its `index.lock` on `SIGTERM`.
const KILL_GRACE: Duration = Duration::from_millis(20);
/// Longest the wait for a captured child sleeps before it looks at cancellation again.
const POLL: Duration = Duration::from_millis(20);

/// A throwaway index file in the repository's Git directory.
pub(crate) struct TempIndex(PathBuf);

impl TempIndex {
    pub(crate) fn new(repo: &crate::Repo) -> Self {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        Self(repo.git_dir.join(format!("openidea-index-{}-{n}", std::process::id())))
    }

    pub(crate) fn env(&self) -> [(&'static str, &std::ffi::OsStr); 1] {
        [("GIT_INDEX_FILE", self.0.as_os_str())]
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("lock"));
    }
}

/// Git executable of the user's global settings (`None` = auto-detect). Never a project's: a
/// project's repositories carry their own ([`crate::Repo::set_git_executable`]).
static DEFAULT: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

/// Sets (or clears, with `None` / an empty path) the git executable of repositories that have
/// none of their own, from the global settings only.
pub fn set_default_git_executable(path: Option<&Path>) {
    let path = path.filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf);
    *DEFAULT.write().unwrap_or_else(|e| e.into_inner()) = path;
}

/// Environment that routes credential prompts (`ssh` passphrases and host keys,
/// HTTPS user names and passwords) to the UI; empty = prompts fail.
static ASKPASS: std::sync::RwLock<Vec<(String, String)>> = std::sync::RwLock::new(Vec::new());

pub fn set_askpass_env(env: Vec<(String, String)>) {
    *ASKPASS.write().unwrap_or_else(|e| e.into_inner()) = env;
}

/// The environment [`set_askpass_env`] installed, for other tools that start `ssh`
/// (`svn+ssh://`).
pub fn askpass_env() -> Vec<(String, String)> {
    ASKPASS.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Called once per git child with its id, success flag, and stderr.
pub type GitCommandObserver = std::sync::Arc<dyn Fn(u64, bool, &str) + Send + Sync>;

static COMMAND_OBSERVER: std::sync::RwLock<Option<(&'static str, GitCommandObserver)>> = std::sync::RwLock::new(None);

/// Installs the completion observer and the environment variable carrying each
/// child's unique id to its credential helper.
pub fn set_git_command_observer(env_name: &'static str, observer: GitCommandObserver) {
    *COMMAND_OBSERVER.write().unwrap_or_else(|e| e.into_inner()) = Some((env_name, observer));
}

struct CommandSession {
    id: u64,
    observer: Option<GitCommandObserver>,
}

impl CommandSession {
    fn start(cmd: &mut Command) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let hook = COMMAND_OBSERVER.read().unwrap_or_else(|e| e.into_inner()).clone();
        let observer = hook.map(|(env_name, observer)| {
            cmd.env(env_name, id.to_string());
            observer
        });
        Self { id, observer }
    }

    fn finish(&mut self, success: bool, stderr: &str) {
        if let Some(observer) = self.observer.take() {
            observer(self.id, success, stderr);
        }
    }
}

impl Drop for CommandSession {
    fn drop(&mut self) {
        // Cancellation or an I/O error discards only this child's pending answers.
        self.finish(false, "");
    }
}

/// Locates the auto-detected git executable once per process.
///
/// GUI apps on macOS start with a minimal `PATH`, so a few well-known install
/// locations are probed after the `PATH` lookup.
fn detected_git() -> Option<&'static Path> {
    static GIT: OnceLock<Option<PathBuf>> = OnceLock::new();
    GIT.get_or_init(|| {
        if let Some(explicit) = std::env::var_os("OPENIDEA_GIT").map(PathBuf::from).filter(|p| p.is_file()) {
            return Some(explicit);
        }
        #[cfg(windows)]
        let prefer_real = |found: PathBuf| prefer_real_git(found, Path::is_file);
        #[cfg(not(windows))]
        let prefer_real = |found: PathBuf| found;
        if let Ok(found) = which::which("git") {
            return Some(prefer_real(found));
        }
        let candidates: &[&str] = if cfg!(windows) {
            &[r"C:\Program Files\Git\cmd\git.exe", r"C:\Program Files (x86)\Git\cmd\git.exe"]
        } else {
            &["/opt/homebrew/bin/git", "/usr/local/bin/git", "/usr/bin/git", "/bin/git"]
        };
        candidates.iter().map(PathBuf::from).find(|p| p.is_file()).map(prefer_real)
    })
    .as_deref()
}

/// Git for Windows' `cmd\git.exe` is a launcher that sets up PATH and MSYSTEM and then starts the
/// real `mingw64\bin\git.exe`, so every git call pays a second process creation (a large share
/// of a short read on Windows). Prefer the real binary beside the launcher when it exists.
#[cfg(any(windows, test))]
fn prefer_real_git(found: PathBuf, is_file: impl Fn(&Path) -> bool) -> PathBuf {
    let Some(root) = found
        .parent()
        .filter(|dir| dir.file_name().is_some_and(|name| name.eq_ignore_ascii_case("cmd")))
        .and_then(Path::parent)
        .filter(|_| found.file_name().is_some_and(|name| name.eq_ignore_ascii_case("git.exe")))
    else {
        return found;
    };
    ["mingw64/bin/git.exe", "clangarm64/bin/git.exe", "mingw32/bin/git.exe"]
        .into_iter()
        .map(|rel| root.join(rel))
        .find(|candidate| is_file(candidate))
        .unwrap_or(found)
}

/// Directories Git for Windows' launcher puts on the git child's PATH so hooks (`sh`), remotes
/// (`ssh`) and filters (`git-lfs`) resolve; added when git runs from an installation's real
/// binary directory instead of the launcher.
#[cfg(any(windows, test))]
fn git_install_dirs(binary: &Path) -> Option<Vec<PathBuf>> {
    let bin = binary.parent()?;
    if !bin.file_name()?.eq_ignore_ascii_case("bin") {
        return None;
    }
    let arch = bin.parent()?;
    if !arch
        .file_name()
        .is_some_and(|name| ["mingw64", "mingw32", "clangarm64"].iter().any(|a| name.eq_ignore_ascii_case(a)))
    {
        return None;
    }
    let root = arch.parent()?;
    Some(vec![bin.to_path_buf(), root.join("usr/bin"), root.join("bin"), root.join("cmd")])
}

/// The `MSYSTEM` the launcher sets for an installation's real binary: `MINGW64` for `mingw64\bin`.
#[cfg(any(windows, test))]
fn git_msystem(binary: &Path) -> Option<String> {
    git_install_dirs(binary)?;
    Some(binary.parent()?.parent()?.file_name()?.to_string_lossy().to_ascii_uppercase())
}

/// The auto-detected git executable, if any.
pub fn detected_git_executable() -> Option<PathBuf> {
    detected_git().map(Path::to_path_buf)
}

/// The executable of the repository this thread works in, else the default, else the detected one.
pub(crate) fn git_binary() -> IdeResult<PathBuf> {
    if let Some(own) = crate::scoped_git_executable() {
        return Ok(own.to_path_buf());
    }
    if let Some(default) = DEFAULT.read().unwrap_or_else(|e| e.into_inner()).clone() {
        return Ok(default);
    }
    detected_git()
        .map(Path::to_path_buf)
        .ok_or_else(|| IdeError::unavailable("git executable not found; install git and make sure it is on PATH"))
}

/// `git --version` of `executable` (or the default / detected one), e.g. `git version 2.44.0`.
pub fn git_version(executable: Option<&Path>) -> IdeResult<String> {
    let exe = match executable.filter(|p| !p.as_os_str().is_empty()) {
        Some(p) => p.to_path_buf(),
        None => git_binary()?,
    };
    let mut cmd = Command::new(&exe);
    cmd.env("LC_ALL", "C");
    ide_core::process::prepare_tool(&mut cmd, None).arg("--version").stdin(Stdio::null());
    let out = cmd.output().map_err(|e| IdeError::unavailable(format!("cannot run {}: {e}", exe.display())))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || !text.starts_with("git version") {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(IdeError::invalid(format!(
            "{} is not a git executable{}",
            exe.display(),
            if err.is_empty() { String::new() } else { format!(": {err}") }
        )));
    }
    Ok(text)
}

/// `CreateProcessW` takes at most 32767 chars including the NUL; leave slack for quoting.
pub(crate) const WINDOWS_LIMIT: usize = 32_000;
/// Linux caps one argument at 128 KiB (`MAX_ARG_STRLEN`); macOS the whole `ARG_MAX` (1 MiB, env included).
pub(crate) const UNIX_LIMIT: usize = 120_000;

/// The longest command line this platform's process spawning accepts.
pub(crate) fn command_line_limit() -> usize {
    if cfg!(windows) { WINDOWS_LIMIT } else { UNIX_LIMIT }
}

/// Slack for the program path and the `-c` options [`command`] adds.
const COMMAND_LINE_SLACK: usize = 512;

/// Budget for `base` (two quotes and one separator per argument) plus [`COMMAND_LINE_SLACK`].
pub(crate) fn base_command_line_len(base: &[&str]) -> usize {
    base.iter().map(|a| a.len() + 3).sum::<usize>() + COMMAND_LINE_SLACK
}

/// Splits `paths` into runs whose length (`base_len` plus each path, two quotes, and a separator)
/// stays within `limit`. A path that alone exceeds the remaining room still gets a batch
/// of its own, so every call makes progress; an empty list yields no batches.
pub(crate) fn batch_paths(base_len: usize, paths: &[String], limit: usize) -> Vec<&[String]> {
    let mut batches = Vec::new();
    let mut start = 0;
    while start < paths.len() {
        let mut len = base_len;
        let mut end = start;
        while end < paths.len() {
            // Windows quotes arguments containing spaces or tabs; reserve both quotes on every platform.
            let next = len + paths[end].len() + 3;
            if next > limit && end > start {
                break;
            }
            len = next;
            end += 1;
        }
        batches.push(&paths[start..end]);
        start = end;
    }
    batches
}

/// [`run`] with a list of paths appended after `--`, split into as many invocations as
/// the platform's command-line limit needs (a large rollback would otherwise fail with
/// `os error 206` on Windows). `args` must already carry `--literal-pathspecs` and
/// end with `--`; the output joins every batch's, and the first error stops the rest.
pub(crate) fn run_paths_env(
    root: &Path,
    args: &[&str],
    paths: &[String],
    stdin: Option<&[u8]>,
    env: &[(&str, &std::ffi::OsStr)],
) -> IdeResult<Output> {
    let mut out = Output { stdout: Vec::new(), stderr: Vec::new(), code: Some(0) };
    if paths.is_empty() {
        return Ok(out);
    }
    let base_len = base_command_line_len(args);
    for batch in batch_paths(base_len, paths, command_line_limit()) {
        let mut full: Vec<&str> = args.to_vec();
        full.extend(batch.iter().map(String::as_str));
        let batch = run_env(root, &full, stdin, env)?;
        out.stdout.extend(batch.stdout);
        out.stderr.extend(batch.stderr);
        out.code = batch.code;
    }
    Ok(out)
}

/// [`run_paths_env`] without extra environment variables.
pub(crate) fn run_paths(root: &Path, args: &[&str], paths: &[String]) -> IdeResult<Output> {
    run_paths_env(root, args, paths, None, &[])
}

const RESTRICTED_CONFIG: [&str; 9] = [
    "core.fsmonitor=false",
    "core.hooksPath=",
    // `git diff` writes the index back after refreshing it, and that write runs the hooks a
    // config names for `post-index-change`, which `core.hooksPath` does not reach.
    "diff.autoRefreshIndex=false",
    "hook.post-index-change.enabled=false",
    "diff.external=",
    "core.attributesFile=",
    "submodule.recurse=false",
    "log.showSignature=false",
    "safe.bareRepository=explicit",
];

/// The keys that name a signature verifier; `gpg.openpgp.program` is an alias of `gpg.program`.
const VERIFIER_KEYS: [&str; 4] = ["gpg.program", "gpg.openpgp.program", "gpg.ssh.program", "gpg.x509.program"];

/// A program path git opens directly and cannot find, as nothing exists below a regular file.
/// An empty name is not enough: Git for Windows looks it up on `PATH` and runs a file named `.exe`.
fn no_program() -> &'static std::ffi::OsStr {
    static PATH: OnceLock<std::ffi::OsString> = OnceLock::new();
    PATH.get_or_init(|| match std::env::current_exe() {
        Ok(exe) if exe.is_absolute() => exe.join("no-program").into_os_string(),
        _ => Default::default(),
    })
}

/// Keeps `cmd`, a git that reads a repository, from running what that repository's config names
/// for a read: the fsmonitor hook, hooks, the external diff, a signature verifier and a lazy
/// fetch. Call it before the subcommand is added. Clean and process filters have a key per
/// driver ([`filter_overrides_from`] empties those); signing, transport and credential helpers
/// are not covered.
pub fn restrict(cmd: &mut Command) {
    restrict_repository_programs(cmd);
    // Older Git versions ignore GIT_NO_LAZY_FETCH. Restricted reads need no transports.
    cmd.env("GIT_ALLOW_PROTOCOL", "");
}

fn restrict_repository_programs(cmd: &mut Command) {
    for setting in RESTRICTED_CONFIG {
        cmd.arg("-c").arg(setting);
    }
    for key in VERIFIER_KEYS {
        let mut setting = std::ffi::OsString::from(format!("{key}="));
        setting.push(no_program());
        cmd.arg("-c").arg(setting);
    }
    cmd.env_remove("GIT_EXTERNAL_DIFF").env("GIT_NO_LAZY_FETCH", "1").env("GIT_OPTIONAL_LOCKS", "0");
}

/// Leading options for a git whose printed commit messages or names the IDE reads: each commit is
/// converted to UTF-8 from the encoding it names, instead of being printed in
/// `i18n.logOutputEncoding`, which defaults to `i18n.commitEncoding`. Not for every git: `git stash`
/// writes HEAD's subject into its own message in that encoding.
pub(crate) const UTF8_LOG_OUTPUT: [&str; 2] = ["-c", "i18n.logOutputEncoding=UTF-8"];

/// Paths relative to the repository root whatever the user's `diff.relative` is. `--no-relative`
/// says the same but needs Git 2.28; an older Git rejects it and prints `git diff`'s usage.
pub(crate) const NO_RELATIVE_DIFF: [&str; 2] = ["-c", "diff.relative=false"];

/// Adds git arguments. On Windows an MSYS2 or Cygwin `git.exe` (`msys64\usr\bin\git.exe`) expands
/// unquoted wildcards, braces and quotes itself, turning `main^{commit}` into `main^commit`,
/// `*.rs` into file names and `don't` into `dont`, so those arguments are always quoted; any
/// other `git.exe` reads them the same.
fn add_args<I, S>(cmd: &mut Command, args: I) -> &mut Command
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    for arg in args {
        let arg = arg.as_ref();
        #[cfg(windows)]
        if let Some(quoted) = arg.to_str().and_then(quoted_against_globbing) {
            use std::os::windows::process::CommandExt;
            cmd.raw_arg(quoted);
            continue;
        }
        cmd.arg(arg);
    }
    cmd
}

/// `arg` in double quotes (the Windows command-line rules) when Cygwin would glob it unquoted.
#[cfg_attr(not(windows), allow(dead_code))]
fn quoted_against_globbing(arg: &str) -> Option<String> {
    // The characters that make Cygwin's `globify` rewrite a word.
    if !arg.starts_with('~') && !arg.contains(['?', '*', '[', '"', '\'', '(', ')', '{', '}']) {
        return None;
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
            }
        }
        if c != '\\' {
            out.push(c);
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    Some(out)
}

/// Builds a `git` command with the environment every invocation needs.
pub(crate) fn command(root: &Path) -> IdeResult<Command> {
    command_with_transport(root, false)
}

fn command_with_transport(root: &Path, settings_transport: bool) -> IdeResult<Command> {
    let restricted = !crate::execution_allowed();
    let binary = if restricted {
        detected_git().ok_or_else(|| IdeError::unavailable("git executable not found"))?.to_path_buf()
    } else {
        git_binary()?
    };
    let mut cmd = Command::new(&binary);
    if restricted && settings_transport {
        restrict_repository_programs(&mut cmd);
    } else if restricted {
        restrict(&mut cmd);
    }
    cmd.current_dir(root)
        .arg("-c")
        .arg("core.quotepath=off")
        .arg("-c")
        .arg("color.ui=false")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("GIT_PAGER", "cat")
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env_remove(ide_core::process::ASKPASS_SILENT_ENV)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    for (k, v) in ASKPASS.read().unwrap_or_else(|e| e.into_inner()).iter() {
        cmd.env(k, v);
    }
    if restricted {
        ide_core::process::prepare(&mut cmd);
    } else {
        ide_core::process::prepare_tool(&mut cmd, None);
    }
    #[cfg(windows)]
    prepend_git_install_path(&mut cmd, &binary);
    Ok(cmd)
}

/// Puts Git for Windows' own directories before the inherited PATH when git runs from its real
/// binary, as the `cmd\git.exe` launcher does for the processes it starts.
#[cfg(windows)]
fn prepend_git_install_path(cmd: &mut Command, binary: &Path) {
    let Some(dirs) = git_install_dirs(binary) else { return };
    let current = cmd
        .get_envs()
        .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case("PATH"))
        .and_then(|(_, value)| value.map(std::ffi::OsStr::to_owned))
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let existing: Vec<PathBuf> = std::env::split_paths(&current).collect();
    let mut paths = dirs;
    paths.retain(|dir| {
        let dir = dir.to_string_lossy();
        !existing.iter().any(|have| have.to_string_lossy().eq_ignore_ascii_case(&dir))
    });
    paths.extend(existing);
    if let Ok(joined) = std::env::join_paths(paths) {
        cmd.env("PATH", joined);
    }
    let msystem_set = cmd.get_envs().any(|(key, value)| key.eq_ignore_ascii_case("MSYSTEM") && value.is_some());
    if !msystem_set
        && std::env::var_os("MSYSTEM").is_none()
        && let Some(msystem) = git_msystem(binary)
    {
        cmd.env("MSYSTEM", msystem);
    }
}

pub(crate) struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: Option<i32>,
}

impl Output {
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Runs git to completion, optionally feeding `stdin`. Never fails on a non-zero exit.
pub(crate) fn run_raw(root: &Path, args: &[&str], stdin: Option<&[u8]>) -> IdeResult<Output> {
    run_raw_env(root, args, stdin, &[])
}

/// [`run_raw`] with extra environment variables (e.g. a temporary `GIT_INDEX_FILE`).
pub(crate) fn run_raw_env(
    root: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    env: &[(&str, &std::ffi::OsStr)],
) -> IdeResult<Output> {
    let first = run_raw_env_once(root, args, stdin, env)?;
    if !retryable_index_conflict(args, &first) {
        return Ok(first);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(first);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
        if Instant::now() >= deadline {
            return Ok(first);
        }
        let out = run_raw_env_once(root, args, stdin, env)?;
        if !retryable_index_conflict(args, &out) {
            return Ok(out);
        }
    }
}

/// git reporting that it could not replace `.git/index`: on Windows the file cannot be
/// renamed over while another process still has it open, which is no `index.lock` conflict.
const INDEX_WRITE_BLOCKED: &str = "fatal: Could not write new index file.";

fn retryable_index_conflict(args: &[&str], out: &Output) -> bool {
    // These builtins take the index lock before changing the index, worktree or refs.
    // switch folds post-checkout hook failures to exit 1, unlike checkout/restore
    // path operations, whose hooks can return 128 after files have already changed.
    // Keep commit, update-index, merge, rebase, stash and streaming operations out:
    // a lock error there can follow partial work. Interactive modes are excluded too.
    let args = args.strip_prefix(&["--literal-pathspecs"]).unwrap_or(args);
    let Some((sub, options)) = args.split_first() else { return false };
    if !matches!(*sub, "switch" | "add" | "rm" | "reset")
        || options
            .iter()
            .take_while(|arg| **arg != "--")
            .any(|arg| matches!(*arg, "-p" | "--patch" | "-i" | "--interactive" | "-e" | "--edit" | "--soft"))
        || out.code != Some(128)
        || !out.stdout.is_empty()
    {
        return false;
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let Some(first) = stderr.lines().next() else { return false };
    if let Some(path) = first.strip_prefix("fatal: Unable to create '") {
        return path
            .strip_suffix("': File exists.")
            .is_some_and(|path| path.ends_with("/index.lock") || path.ends_with("\\index.lock"));
    }
    // `.git/index` keeps its previous entries when the new file could not replace it, so
    // rerunning is safe for the builtins that take the lock before changing anything.
    // switch may already have updated the worktree by then, and `rm` without `--cached`
    // has deleted the files before it writes the index.
    if first == INDEX_WRITE_BLOCKED {
        return match *sub {
            "switch" => false,
            "rm" => options.contains(&"--cached"),
            _ => true,
        };
    }
    false
}

fn run_raw_env_once(
    root: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    env: &[(&str, &std::ffi::OsStr)],
) -> IdeResult<Output> {
    let mut cmd = command(root)?;
    for (k, v) in env {
        cmd.env(k, v);
    }
    add_args(&mut cmd, args)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    tracing::debug!(?args, "git");
    let refresh = IndexRefresh::before(root, args, env);
    let mut session = CommandSession::start(&mut cmd);
    let mut child = cmd.spawn().map_err(spawn_error)?;
    let writer = match (stdin, child.stdin.take()) {
        (Some(data), Some(mut pipe)) => {
            let data = data.to_vec();
            Some(std::thread::spawn(move || {
                // A broken pipe just means git stopped reading early; its exit status tells the story.
                let _ = pipe.write_all(&data);
            }))
        }
        _ => None,
    };
    let out = child.wait_with_output()?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    session.finish(out.status.success(), &String::from_utf8_lossy(&out.stderr));
    refresh.after();
    let mut out = Output { stdout: out.stdout, stderr: out.stderr, code: out.status.code() };
    if diffs_outside_a_repository(args, &out)
        && let Some(reason) = untrusted(root, env)
    {
        out = Output { stdout: Vec::new(), stderr: reason, code: Some(128) };
    }
    Ok(out)
}

/// `git diff` that found no repository and fell back to comparing two paths (`--no-index`), whose
/// usage then rejects the repository options (`unknown option 'cached'`).
fn diffs_outside_a_repository(args: &[&str], out: &Output) -> bool {
    subcommand(args) == "diff"
        && !args.contains(&"--no-index")
        && out.code == Some(129)
        && String::from_utf8_lossy(&out.stderr).contains("git diff --no-index")
}

/// Git's own explanation when it doesn't trust the repository at `root` (owned by another user,
/// not listed in `safe.directory`): commands that need a repository stop with it, but `git diff`
/// treats the folder as no repository at all.
fn untrusted(root: &Path, env: &[(&str, &std::ffi::OsStr)]) -> Option<Vec<u8>> {
    let mut cmd = command(root).ok()?;
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.args(["rev-parse", "--git-dir"]).stdin(Stdio::null()).output().ok()?;
    (!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("dubious ownership")).then_some(out.stderr)
}

/// `git diff` against the working tree rewrites the index when it meets files whose stat data
/// is stale (`diff.autoRefreshIndex`), even under `--no-optional-locks`. Like status's
/// write-back, that is a side effect of reading: recorded as ours, watchers don't report it as
/// a repository change. Otherwise a view that re-reads on repository changes re-triggers itself,
/// endlessly where git and gix disagree on stat data (Windows, #4792).
struct IndexRefresh(Option<(PathBuf, crate::index_writes::Stamp)>);

impl IndexRefresh {
    fn before(root: &Path, args: &[&str], env: &[(&str, &std::ffi::OsStr)]) -> Self {
        let reads_worktree = subcommand(args) == "diff"
            && !args.iter().any(|a| matches!(*a, "--cached" | "--staged" | "--no-index"))
            && !env.iter().any(|(k, _)| *k == "GIT_INDEX_FILE");
        Self(reads_worktree.then(|| index_file(root)).flatten().map(|index| {
            let stamp = crate::index_writes::stamp(&index);
            (index, stamp)
        }))
    }

    fn after(self) {
        if let Some((index, stamp)) = self.0
            && !stamp.still_holds(&index)
        {
            crate::index_writes::lock().record(&index);
        }
    }
}

/// The index of the working tree at `root`: `.git/index`, or a linked worktree's own index
/// in the gitdir its `.git` file names.
fn index_file(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git.join("index"));
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let dir = Path::new(text.trim().strip_prefix("gitdir:")?.trim());
    Some(root.join(dir).join("index"))
}

/// Captures binary/NUL-delimited read output while allowing cancellation to kill git.
pub(crate) fn run_cancellable(root: &Path, args: &[&str], cancel: &CancellationToken) -> IdeResult<Output> {
    let out = run_cancellable_raw(root, args, cancel)?;
    if out.code == Some(0) { Ok(out) } else { Err(failure(args, &out.stderr, &out.stdout, out.code)) }
}

/// Cancellable capture preserving exit codes for commands with documented non-error states.
pub(crate) fn run_cancellable_raw(root: &Path, args: &[&str], cancel: &CancellationToken) -> IdeResult<Output> {
    run_cancellable_raw_stdin(root, args, None, cancel)
}

/// Like `run_cancellable`, feeding `stdin` to git. Revisions and paths passed through
/// `--stdin` are not bound by the command-line length limit (Windows: ~32K characters).
pub(crate) fn run_cancellable_stdin(
    root: &Path,
    args: &[&str],
    stdin: &[u8],
    cancel: &CancellationToken,
) -> IdeResult<Output> {
    let out = run_cancellable_raw_stdin(root, args, Some(stdin), cancel)?;
    if out.code == Some(0) { Ok(out) } else { Err(failure(args, &out.stderr, &out.stdout, out.code)) }
}

fn run_cancellable_raw_stdin(
    root: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    cancel: &CancellationToken,
) -> IdeResult<Output> {
    run_capture(root, args, stdin, cancel, usize::MAX, Credentials::Interactive, &[])
}

/// Options for a `git diff` that reads the working tree in Restricted Mode: git asks a submodule
/// with changes for its own status, and for its own diff when `diff.submodule` says so, and both
/// run under the submodule's config.
pub(crate) fn submodule_guards() -> &'static [&'static str] {
    if crate::execution_allowed() { &[] } else { &["--ignore-submodules=dirty", "--submodule=short"] }
}

/// Neutralizes repository clean/process filters for a read of working-tree bytes.
/// Git still applies them with --no-ext-diff and --no-textconv.
pub(crate) fn filter_overrides(root: &Path, cancel: &CancellationToken) -> IdeResult<Vec<String>> {
    if crate::execution_allowed() {
        return Ok(Vec::new());
    }
    let config = run_bounded(root, &["config", "--null", "--list"], cancel, 4 << 20)?;
    filter_overrides_from(&config.stdout)
}

/// `-c` arguments that empty every clean and process filter in `config`, the output of
/// `git config --null --list`. Fails when one of them cannot be emptied this way: git splits
/// `-c name=value` at the first `=`, and a name that is not UTF-8 does not reach git as it is
/// on every platform.
pub fn filter_overrides_from(config: &[u8]) -> IdeResult<Vec<String>> {
    let mut overrides = Vec::new();
    for record in config.split(|b| *b == 0) {
        let key = record.split(|b| *b == b'\n').next().unwrap_or_default();
        let required = key.ends_with(b".required");
        if !key.starts_with(b"filter.") || !(key.ends_with(b".clean") || key.ends_with(b".process") || required) {
            continue;
        }
        let Some(key) = std::str::from_utf8(key).ok().filter(|key| !key.contains('=')) else {
            let key = String::from_utf8_lossy(key);
            return Err(IdeError::invalid(format!("git cannot be told to skip the filter setting `{key}`")));
        };
        overrides.push("-c".into());
        overrides.push(format!("{key}={}", if required { "false" } else { "" }));
    }
    Ok(overrides)
}

/// Cancellable capture with bounded stdout and stderr; stops git on overflow.
pub(crate) fn run_bounded(root: &Path, args: &[&str], cancel: &CancellationToken, max: usize) -> IdeResult<Output> {
    run_bounded_env(root, args, cancel, max, &[])
}

pub(crate) fn run_bounded_env(
    root: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    max: usize,
    env: &[(&str, &std::ffi::OsStr)],
) -> IdeResult<Output> {
    let out = run_capture(root, args, None, cancel, max, Credentials::Interactive, env)?;
    if out.code == Some(0) { Ok(out) } else { Err(failure(args, &out.stderr, &out.stdout, out.code)) }
}

pub(crate) fn run_bounded_with_input(
    root: &Path,
    args: &[&str],
    input: &[u8],
    max: usize,
    env: &[(&str, &std::ffi::OsStr)],
) -> IdeResult<Output> {
    run_capture(root, args, Some(input), &CancellationToken::new(), max, Credentials::Saved, env)
}

/// Quiet transport that may still obtain credentials from the IDE's saved store.
pub(crate) fn run_with_saved_credentials(root: &Path, args: &[&str], cancel: &CancellationToken) -> IdeResult<Output> {
    let out = run_with_saved_credentials_raw(root, args, cancel)?;
    if out.code == Some(0) { Ok(out) } else { Err(failure(args, &out.stderr, &out.stdout, out.code)) }
}

pub(crate) fn run_with_saved_credentials_raw(
    root: &Path,
    args: &[&str],
    cancel: &CancellationToken,
) -> IdeResult<Output> {
    run_capture(root, args, None, cancel, 1 << 20, Credentials::Saved, &[])
}

fn suppress_credential_prompts(cmd: &mut Command) {
    cmd.env("GCM_INTERACTIVE", "never");
    let ide_askpass = cmd.get_envs().any(|(key, value)| key == ide_core::process::ASKPASS_PORT_ENV && value.is_some());
    if ide_askpass {
        cmd.env(ide_core::process::ASKPASS_SILENT_ENV, "1");
    } else {
        cmd.args(["-c", "credential.interactive=false"])
            .env("GIT_ASKPASS", no_program())
            .env("SSH_ASKPASS", no_program())
            .env("SSH_ASKPASS_REQUIRE", "never");
    }
}

pub(crate) fn settings_transport(
    root: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    prompts: bool,
) -> IdeResult<Output> {
    let max = if prompts { usize::MAX } else { 1 << 20 };
    run_capture(root, args, None, cancel, max, Credentials::SettingsSync { prompts }, &[])
}

enum Credentials {
    SettingsSync { prompts: bool },
    Interactive,
    Saved,
}

fn run_capture(
    root: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    cancel: &CancellationToken,
    max: usize,
    credentials: Credentials,
    env: &[(&str, &std::ffi::OsStr)],
) -> IdeResult<Output> {
    if cancel.is_cancelled() {
        return Err(IdeError::cancelled());
    }
    let mut cmd = command_with_transport(root, matches!(credentials, Credentials::SettingsSync { .. }))?;
    match credentials {
        Credentials::Interactive | Credentials::SettingsSync { prompts: true } => {}
        Credentials::Saved | Credentials::SettingsSync { prompts: false } => suppress_credential_prompts(&mut cmd),
    }
    add_args(&mut cmd, args).envs(env.iter().copied());
    let refresh = IndexRefresh::before(root, args, env);
    let mut session = CommandSession::start(&mut cmd);
    let out = capture_command(cmd, stdin, cancel, max, "git")?;
    session.finish(out.code == Some(0), &String::from_utf8_lossy(&out.stderr));
    refresh.after();
    Ok(out)
}

enum StdoutSink<'a> {
    Buffer { max: usize },
    Lines(&'a mut (dyn FnMut(&[u8]) + Send)),
}

pub(crate) fn capture_command(
    cmd: Command,
    stdin: Option<&[u8]>,
    cancel: &CancellationToken,
    max: usize,
    program: &str,
) -> IdeResult<Output> {
    capture_with_stdout(cmd, stdin, cancel, StdoutSink::Buffer { max }, max, true, program)
}

fn capture_with_stdout(
    mut cmd: Command,
    stdin: Option<&[u8]>,
    cancel: &CancellationToken,
    stdout_sink: StdoutSink<'_>,
    stderr_max: usize,
    fail_on_stderr_overflow: bool,
    program: &str,
) -> IdeResult<Output> {
    use std::io::BufRead;
    if cancel.is_cancelled() {
        return Err(IdeError::cancelled());
    }
    let overflow = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    own_group(&mut cmd);
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            IdeError::unavailable(format!("could not run {program}: {error}"))
        } else {
            error.into()
        }
    })?;
    let stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let stdin_pipe = child.stdin.take();
    std::thread::scope(|scope| {
        let writer = match (stdin, stdin_pipe) {
            (Some(data), Some(mut pipe)) => Some(scope.spawn(move || {
                // A broken pipe just means git stopped reading early; its exit status tells the story.
                let _ = pipe.write_all(data);
            })),
            _ => None,
        };
        // When both readers finish, their senders disconnect the channel and wake the child wait.
        let (closed_tx, closed) = mpsc::channel::<()>();
        let out_closed = closed_tx.clone();
        let out_overflow = overflow.clone();
        let stdout_max = match stdout_sink {
            StdoutSink::Buffer { max } => max,
            StdoutSink::Lines(_) => stderr_max,
        };
        let stdout = scope.spawn(move || {
            let _closed_tx = out_closed;
            match stdout_sink {
                StdoutSink::Buffer { max } => {
                    let mut pipe = stdout_pipe;
                    let mut bytes = Vec::new();
                    (&mut pipe).take(max.saturating_add(1) as u64).read_to_end(&mut bytes)?;
                    if bytes.len() > max {
                        out_overflow.store(true, std::sync::atomic::Ordering::Release);
                        std::io::copy(&mut pipe, &mut std::io::sink())?;
                    }
                    Ok::<_, std::io::Error>(bytes)
                }
                StdoutSink::Lines(on_line) => {
                    let mut reader = std::io::BufReader::with_capacity(1 << 16, stdout_pipe);
                    let mut carry = Vec::new();
                    loop {
                        if cancel.is_cancelled() {
                            break;
                        }
                        let buf = reader.fill_buf()?;
                        if buf.is_empty() {
                            if !carry.is_empty() {
                                on_line(&carry);
                            }
                            break;
                        }
                        let mut consumed = 0;
                        while let Some(pos) = buf[consumed..].iter().position(|&b| b == b'\n') {
                            let end = consumed + pos + 1;
                            if carry.is_empty() {
                                on_line(&buf[consumed..end]);
                            } else {
                                carry.extend_from_slice(&buf[consumed..end]);
                                on_line(&carry);
                                carry.clear();
                            }
                            consumed = end;
                        }
                        if consumed < buf.len() {
                            carry.extend_from_slice(&buf[consumed..]);
                        }
                        let len = buf.len();
                        reader.consume(len);
                    }
                    Ok(Vec::new())
                }
            }
        });
        let err_overflow = overflow.clone();
        let stderr = scope.spawn(move || {
            let _closed_tx = closed_tx;
            let mut bytes = Vec::new();
            (&mut stderr_pipe).take(stderr_max.saturating_add(1) as u64).read_to_end(&mut bytes)?;
            if bytes.len() > stderr_max {
                if fail_on_stderr_overflow {
                    err_overflow.store(true, std::sync::atomic::Ordering::Release);
                } else {
                    bytes.truncate(stderr_max);
                }
                std::io::copy(&mut stderr_pipe, &mut std::io::sink())?;
            }
            Ok::<_, std::io::Error>(bytes)
        });
        let mut pipes_open = true;
        let mut backoff = Duration::from_micros(100);
        let status = loop {
            if cancel.is_cancelled() || overflow.load(std::sync::atomic::Ordering::Acquire) {
                terminate_tree(&mut child, KILL_GRACE);
                let _ = stdout.join();
                let _ = stderr.join();
                if let Some(w) = writer {
                    let _ = w.join();
                }
                return Err(if cancel.is_cancelled() {
                    IdeError::cancelled()
                } else {
                    IdeError::invalid(format!("{program} output exceeds {stdout_max} bytes"))
                });
            }
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if pipes_open {
                // Cancellation and overflow are only noticed between wake-ups, so wait at most one
                // `POLL` for them; the pipes closing ends the wait at once.
                pipes_open = !matches!(closed.recv_timeout(POLL), Err(mpsc::RecvTimeoutError::Disconnected));
            } else {
                // Reap promptly after EOF, but back off if the child keeps running without its pipes.
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(POLL);
            }
        };
        if let Some(w) = writer {
            let _ = w.join();
        }
        let join = |thread: std::thread::ScopedJoinHandle<'_, std::io::Result<Vec<u8>>>| {
            thread
                .join()
                .map_err(|_| IdeError::internal(format!("{program} output reader panicked")))?
                .map_err(IdeError::from)
        };
        let out = Output { stdout: join(stdout)?, stderr: join(stderr)?, code: status.code() };
        if out.stdout.len() > stdout_max || (fail_on_stderr_overflow && out.stderr.len() > stderr_max) {
            return Err(IdeError::invalid(format!("{program} output exceeds {stdout_max} bytes")));
        }
        Ok(out)
    })
}

/// Hands git's stdout to `on_line` one line at a time (each with its `\n`, if any) instead
/// of holding it, for output too large to keep; cancellation kills git. Fails like
/// [`run_cancellable`] on a non-zero exit status.
pub(crate) fn run_cancellable_lines(
    root: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    on_line: &mut (dyn FnMut(&[u8]) + Send),
) -> IdeResult<()> {
    const STDERR_MAX: usize = 1 << 20;
    if cancel.is_cancelled() {
        return Err(IdeError::cancelled());
    }
    let mut cmd = command(root)?;
    add_args(&mut cmd, args);
    let mut session = CommandSession::start(&mut cmd);
    let out = capture_with_stdout(cmd, None, cancel, StdoutSink::Lines(on_line), STDERR_MAX, false, "git")?;
    session.finish(out.code == Some(0), &String::from_utf8_lossy(&out.stderr));
    if out.code == Some(0) { Ok(()) } else { Err(failure(args, &out.stderr, b"", out.code)) }
}

/// Runs git and maps a non-zero exit status to an error carrying git's message.
pub(crate) fn run(root: &Path, args: &[&str], stdin: Option<&[u8]>) -> IdeResult<Output> {
    let out = run_raw(root, args, stdin)?;
    if out.code == Some(0) { Ok(out) } else { Err(failure(args, &out.stderr, &out.stdout, out.code)) }
}

/// [`run`] with extra environment variables.
pub(crate) fn run_env(
    root: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    env: &[(&str, &std::ffi::OsStr)],
) -> IdeResult<Output> {
    let out = run_raw_env(root, args, stdin, env)?;
    if out.code == Some(0) { Ok(out) } else { Err(failure(args, &out.stderr, &out.stdout, out.code)) }
}

fn spawn_error(e: std::io::Error) -> IdeError {
    if e.kind() == std::io::ErrorKind::NotFound {
        IdeError::unavailable(format!("could not run git: {e}"))
    } else {
        e.into()
    }
}

pub(crate) fn failure(args: &[&str], stderr: &[u8], stdout: &[u8], code: Option<i32>) -> IdeError {
    let stderr = String::from_utf8_lossy(stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(stdout).trim().to_string();
    let mut msg = if stderr.is_empty() {
        stdout.clone()
    } else {
        // Merge/rebase/stash report conflicts on stdout; keep them next to the error.
        let conflicts: Vec<&str> = stdout.lines().filter(|l| l.starts_with("CONFLICT")).collect();
        if conflicts.is_empty() { stderr } else { format!("{}\n{stderr}", conflicts.join("\n")) }
    };
    if msg.is_empty() {
        let sub = subcommand(args);
        msg = match code {
            Some(c) => format!("git {sub} failed with exit code {c}"),
            None => format!("git {sub} was terminated"),
        };
    }
    IdeError::new(classify(&msg), msg)
}

fn subcommand<'a>(args: &[&'a str]) -> &'a str {
    let mut skip_next = false;
    for a in args {
        if skip_next {
            skip_next = false;
        } else if *a == "-c" {
            skip_next = true;
        } else if !a.starts_with('-') {
            return a;
        }
    }
    "git"
}

fn classify(msg: &str) -> ide_core::error::ErrorKind {
    use ide_core::error::ErrorKind;
    let lower = msg.to_ascii_lowercase();
    if lower.contains("did not match any file")
        || lower.contains("unknown revision")
        || lower.contains("not found")
        || lower.contains("does not exist")
    {
        ErrorKind::NotFound
    } else if lower.contains("already exists") {
        ErrorKind::AlreadyExists
    } else if lower.contains("permission denied") {
        ErrorKind::PermissionDenied
    } else {
        ErrorKind::Internal
    }
}

/// Runs a (network) command, streaming every progress line to `on_output`.
///
/// Lines are split on both `\r` and `\n` so git's in-place progress counters arrive
/// as separate updates. The child (and, on Unix, its whole process group — ssh,
/// remote helpers) is killed promptly once `cancel` fires.
pub(crate) fn run_streaming(
    root: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    on_output: &dyn Fn(String),
) -> IdeResult<()> {
    run_streaming_env(root, args, &[], cancel, on_output)
}

/// Also feeds machine-readable stdout to the caller, separately from progress and stderr.
pub(crate) fn run_streaming_stdout(
    root: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    on_output: &dyn Fn(String),
    stdout: &mut dyn FnMut(&str),
) -> IdeResult<()> {
    run_streaming_command(root, args, &[], &|| cancel.is_cancelled(), on_output, (Stream::Stdout, stdout), false)
}

/// Also feeds Git's ref status lines on stderr to the caller.
pub(crate) fn run_streaming_stderr(
    root: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    on_output: &dyn Fn(String),
    stderr: &mut dyn FnMut(&str),
    silent: bool,
) -> IdeResult<()> {
    run_streaming_command(root, args, &[], &|| cancel.is_cancelled(), on_output, (Stream::Stderr, stderr), silent)
}

/// [`run_streaming`] with extra environment variables (e.g. a sequence editor).
pub(crate) fn run_streaming_env(
    root: &Path,
    args: &[&str],
    env: &[(&str, &std::ffi::OsStr)],
    cancel: &CancellationToken,
    on_output: &dyn Fn(String),
) -> IdeResult<()> {
    run_streaming_env_until(root, args, env, &|| cancel.is_cancelled(), on_output)
}

/// Like `run_streaming_env`, with a predicate for sessions that can stop cooperatively.
pub(crate) fn run_streaming_env_until(
    root: &Path,
    args: &[&str],
    env: &[(&str, &std::ffi::OsStr)],
    should_cancel: &dyn Fn() -> bool,
    on_output: &dyn Fn(String),
) -> IdeResult<()> {
    run_streaming_command(root, args, env, should_cancel, on_output, (Stream::Stdout, &mut |_| {}), false)
}

fn run_streaming_command(
    root: &Path,
    args: &[&str],
    env: &[(&str, &std::ffi::OsStr)],
    should_cancel: &dyn Fn() -> bool,
    on_output: &dyn Fn(String),
    (capture_stream, capture): (Stream, &mut dyn FnMut(&str)),
    silent: bool,
) -> IdeResult<()> {
    if should_cancel() {
        return Err(IdeError::cancelled());
    }
    let mut cmd = command(root)?;
    for (k, v) in env {
        cmd.env(k, v);
    }
    if silent {
        suppress_credential_prompts(&mut cmd);
    }
    add_args(&mut cmd, args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    own_group(&mut cmd);
    tracing::debug!(?args, "git (streaming)");
    let mut session = CommandSession::start(&mut cmd);
    let mut child = cmd.spawn().map_err(spawn_error)?;

    let (tx, rx) = mpsc::channel::<Event>();
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(spawn_reader(out, tx.clone(), Stream::Stdout));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(spawn_reader(err, tx.clone(), Stream::Stderr));
    }
    drop(tx);

    // Keep the tail of stderr and machine-readable failures from stdout.
    let mut stderr_tail: Vec<String> = Vec::new();
    let mut diagnostics: Vec<String> = Vec::new();
    let mut open = readers.len();
    while open > 0 {
        if should_cancel() {
            terminate_tree(&mut child, KILL_GRACE);
            for r in readers {
                let _ = r.join();
            }
            return Err(IdeError::cancelled());
        }
        match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(Event::Line(stream, line)) => {
                if stream == capture_stream {
                    capture(&line);
                }
                if stream == Stream::Stderr {
                    stderr_tail.push(line.clone());
                    if stderr_tail.len() > 40 {
                        stderr_tail.remove(0);
                    }
                } else if (line.starts_with("CONFLICT") || (args.first() == Some(&"push") && line.starts_with("!\t")))
                    && diagnostics.len() < 40
                {
                    diagnostics.push(line.clone());
                }
                on_output(line);
            }
            Ok(Event::Closed) => open -= 1,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // Pipes are closed; the process is exiting. Still honour cancellation while waiting.
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if should_cancel() {
            terminate_tree(&mut child, KILL_GRACE);
            return Err(IdeError::cancelled());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    for r in readers {
        let _ = r.join();
    }
    if status.success() {
        session.finish(true, &stderr_tail.join("\n"));
        return Ok(());
    }
    let relevant: Vec<&str> =
        diagnostics.iter().chain(stderr_tail.iter()).map(String::as_str).filter(|l| !is_progress_line(l)).collect();
    let msg = relevant.join("\n");
    session.finish(false, &stderr_tail.join("\n"));
    Err(failure(args, msg.as_bytes(), b"", status.code()))
}

fn is_progress_line(line: &str) -> bool {
    let progress_prefixes = [
        "remote: Counting",
        "remote: Compressing",
        "remote: Enumerating",
        "remote: Total",
        "Counting objects",
        "Compressing objects",
        "Enumerating objects",
        "Receiving objects",
        "Resolving deltas",
        "Writing objects",
        "Delta compression",
        "Unpacking objects",
    ];
    progress_prefixes.iter().any(|p| line.starts_with(p))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

enum Event {
    Line(Stream, String),
    Closed,
}

fn spawn_reader(
    mut pipe: impl Read + Send + 'static,
    tx: mpsc::Sender<Event>,
    stream: Stream,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let mut pending: Vec<u8> = Vec::new();
        let flush = |pending: &mut Vec<u8>| {
            if !pending.is_empty() {
                let line = String::from_utf8_lossy(pending).trim_end().to_string();
                pending.clear();
                if !line.is_empty() {
                    let _ = tx.send(Event::Line(stream, line));
                }
            }
        };
        loop {
            match pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    for &b in &buf[..n] {
                        if b == b'\n' || b == b'\r' {
                            flush(&mut pending);
                        } else {
                            pending.push(b);
                        }
                    }
                }
            }
        }
        flush(&mut pending);
        let _ = tx.send(Event::Closed);
    })
}

// Git for Windows ignores GIT_TEST_ASSUME_DIFFERENT_OWNER.
