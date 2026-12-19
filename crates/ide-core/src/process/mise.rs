//! Windows mise shims can expand even a short PATH past cmd.exe's limit.

use super::{
    exceeds_windows_cmd_limit, executable_names, find_executable_in, host_var_os, host_var_os_in, npm_cmd_shim,
};
use crate::CancellationToken;
use crate::cli_process::{CliTool, Decoding};
use crate::version_managers::{MISE, managers_with};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

type Environment = BTreeMap<String, String>;

pub struct MiseProgram {
    pub executable: PathBuf,
    /// For npm, literal Node flags followed by the entry script. Empty for native tools.
    pub prefix_args: Vec<String>,
}

impl MiseProgram {
    pub fn prepend_to(self, args: &mut Vec<String>) -> PathBuf {
        args.splice(0..0, self.prefix_args);
        self.executable
    }
}

/// Launchers that pass program and environment separately (JSON-RPC, agents).
pub fn resolve_mise_program(
    binary: &Path,
    cwd: &Path,
    env: &mut Vec<(String, String)>,
    cancel: Option<&CancellationToken>,
) -> Option<MiseProgram> {
    let mut cmd = Command::new(binary);
    cmd.current_dir(cwd).envs(env.iter().map(|(k, v)| (k, v)));
    let (program, expanded) = resolve_mise_shim(&cmd, cancel)?;
    for (key, value) in expanded {
        env.retain(|(name, _)| !name.eq_ignore_ascii_case(&key));
        env.push((key, value));
    }
    Some(program)
}

/// Only bypass a recognised shim when mise would hand down an oversized PATH.
/// Call on a blocking thread, after setting the working directory and environment.
pub fn resolve_mise_shim(cmd: &Command, cancel: Option<&CancellationToken>) -> Option<(MiseProgram, Environment)> {
    let program = Path::new(cmd.get_program());
    // The bounded queries below also use CliTool.
    if program.file_stem()?.eq_ignore_ascii_case("mise") || cancel.is_some_and(CancellationToken::is_cancelled) {
        return None;
    }
    let var = |key: &str| match cmd.get_envs().find(|(name, _)| name.eq_ignore_ascii_case(key)) {
        Some((_, value)) => value.map(OsStr::to_owned),
        None => match cmd.get_current_dir() {
            Some(dir) => host_var_os_in(dir, key),
            None => host_var_os(key),
        },
    };
    let binary = if program.components().count() == 1 {
        find_executable_in(program.to_str()?, &var("PATH")?, true, Some(".EXE"))?
    } else {
        program.to_owned()
    };
    let parent = binary.parent()?;
    if !parent.file_name()?.eq_ignore_ascii_case("shims") || !binary.is_file() {
        return None;
    }
    let home = var("HOME").or_else(|| var("USERPROFILE")).map(PathBuf::from);
    let manager = managers_with(&var, home.as_deref()).into_iter().find(|m| m.name == MISE)?;
    let shims = dunce::canonicalize(manager.shims()).ok()?;
    if dunce::canonicalize(parent).ok()? != shims {
        return None;
    }
    let mise = find_executable_in("mise.exe", &var("PATH")?, true, Some(".EXE"))?;
    let pathext = var("PATHEXT");
    mise_launch_target(&binary, &shims, pathext.as_deref().and_then(OsStr::to_str), |args| {
        let mut query = with_program(cmd, &mise);
        query.args(args);
        let result = CliTool::new("mise", Decoding::Utf8Lossy).run(query, Duration::from_secs(2), cancel).ok()?;
        result.success.then_some(result.stdout)
    })
}

fn with_program(cmd: &Command, program: &Path) -> Command {
    let mut next = Command::new(program);
    if let Some(dir) = cmd.get_current_dir() {
        next.current_dir(dir);
    }
    for (key, value) in cmd.get_envs() {
        match value {
            Some(value) => next.env(key, value),
            None => next.env_remove(key),
        };
    }
    next
}

pub(super) fn apply(cmd: &mut Command, program: &MiseProgram, expanded: Environment) {
    let mut next = with_program(cmd, &program.executable);
    next.args(&program.prefix_args).args(cmd.get_args()).envs(expanded);
    *cmd = next;
}

fn mise_launch_target(
    binary: &Path,
    shims: &Path,
    pathext: Option<&str>,
    query: impl Fn(&[&str]) -> Option<String>,
) -> Option<(MiseProgram, Environment)> {
    let expanded: Environment = serde_json::from_str(&query(&["env", "--json"])?).ok()?;
    let value = |name: &str| expanded.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
    let path = value("PATH")?;
    if !exceeds_windows_cmd_limit(OsStr::new(path)) {
        return None;
    }
    let name = binary.file_stem()?.to_str()?;
    let output = query(&["which", "--", name])?;
    let target = Path::new(output.trim());
    if !target.is_absolute() {
        return None;
    }
    let native =
        |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com"));
    let is_cmd = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd"));
    let target = if native(target) || is_cmd(target) {
        target.to_owned()
    } else {
        executable_names(target.file_name()?.to_str()?, true, value("PATHEXT").or(pathext))
            .into_iter()
            .filter(|name| !name.contains(['/', '\\']))
            .map(|name| target.with_file_name(name))
            .find(|p| (native(p) || is_cmd(p)) && p.is_file())
            .unwrap_or_else(|| target.with_added_extension("cmd"))
    };
    if !target.is_file() || dunce::canonicalize(&target).ok()?.starts_with(shims) {
        return None;
    }
    let program = if native(&target) {
        MiseProgram { executable: target, prefix_args: Vec::new() }
    } else {
        npm_program(&target, shims, path)?
    };
    Some((program, expanded))
}

// npm's extensionless wrapper is a POSIX script. Its .cmd sibling would lose
// the oversized PATH again, so read the invocation and start Node directly.
fn npm_program(wrapper: &Path, shims: &Path, path: &str) -> Option<MiseProgram> {
    let mut text = String::new();
    std::fs::File::open(wrapper).ok()?.take(16 * 1024).read_to_string(&mut text).ok()?;
    let (entry, mut prefix_args) = npm_cmd_shim(&text)?;
    let dir = wrapper.parent()?;
    let entry = dunce::canonicalize(dir.join(entry)).ok()?;
    if !entry.is_file() || entry.starts_with(shims) {
        return None;
    }
    let executable = std::iter::once(dir.to_owned())
        .chain(std::env::split_paths(OsStr::new(path)))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("node.exe"))
        .find(|p| p.is_file() && dunce::canonicalize(p).is_ok_and(|p| !p.starts_with(shims)))?;
    prefix_args.push(entry.to_str()?.to_owned());
    Some(MiseProgram { executable, prefix_args })
}

