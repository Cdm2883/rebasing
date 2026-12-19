//! Command-line arguments of `openidea`.

use crate::Target;
use std::path::Path;

pub const USAGE: &str = "\
Usage: openidea [options] [[--line <n>] [--column <n>] path[:line[:column]] ...]
       openidea diff <left> <right> [<base>]

Opens folders as projects and files in the editor of the running Rebasing,
starting it if needed. Without paths, brings Rebasing to the front.
Lines and columns start at 1; --line and --column apply to the next path.
With a third file, diff compares left and right against it as their common base.

Options:
  --line <n>     Put the caret on line <n> of the next file
  --column <n>   Put the caret in column <n> of that line
  -h, --help     Show this help
  -v, --version  Show the version
";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Version,
    Open(Vec<Target>),
    Diff(Vec<Target>),
}

/// Parses `args` (without the program name); relative paths resolve against `cwd`.
pub fn parse(args: &[String], cwd: &Path) -> Result<Command, String> {
    parse_with(args, cwd, &|p| p.exists())
}

fn parse_with(args: &[String], cwd: &Path, exists: &dyn Fn(&Path) -> bool) -> Result<Command, String> {
    if args.first().is_some_and(|arg| arg == "diff") {
        return match parse_paths(&args[1..], cwd, exists)? {
            Command::Open(targets) if matches!(targets.len(), 2 | 3) => Ok(Command::Diff(targets)),
            Command::Help => Ok(Command::Help),
            _ => Err("diff needs two or three files".into()),
        };
    }
    parse_paths(args, cwd, exists)
}

fn parse_paths(args: &[String], cwd: &Path, exists: &dyn Fn(&Path) -> bool) -> Result<Command, String> {
    let mut targets = Vec::new();
    let mut options = true;
    let (mut line, mut column) = (None, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if options && flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        match flag {
            "--" if options => options = false,
            "-h" | "--help" if options => return Ok(Command::Help),
            "-v" | "--version" if options => return Ok(Command::Version),
            "--line" | "--column" if options => {
                let value = inline.or_else(|| args.next().cloned()).ok_or(format!("{flag} needs a number"))?;
                let n = position(&value).ok_or(format!("{flag}: not a number from 1: {value}"))?;
                *if flag == "--line" { &mut line } else { &mut column } = Some(n);
            }
            a if options && a.starts_with('-') && a != "-" => return Err(format!("unknown option: {a}")),
            _ => {
                let mut target = target(arg, cwd, exists)?;
                if line.is_some() || column.is_some() {
                    target.line = line.take().or(target.line).or(Some(1));
                    target.column = column.take();
                }
                targets.push(target);
            }
        }
    }
    if line.is_some() || column.is_some() {
        return Err("--line and --column need a file after them".into());
    }
    Ok(Command::Open(targets))
}

/// `arg` as a path, else as `path:line[:column]` when `path` exists.
fn target(arg: &str, cwd: &Path, exists: &dyn Fn(&Path) -> bool) -> Result<Target, String> {
    let path = cwd.join(arg);
    if exists(&path) {
        return Ok(Target { path, line: None, column: None });
    }
    for (base, line, column) in split_position(arg) {
        let path = cwd.join(base);
        if exists(&path) {
            return Ok(Target { path, line: Some(line), column });
        }
    }
    Err(format!("{arg}: no such file or directory"))
}

/// The readings of `arg` as `path:line:column`, then as `path:line`.
fn split_position(arg: &str) -> Vec<(&str, u32, Option<u32>)> {
    let Some((rest, last)) = arg.rsplit_once(':') else { return Vec::new() };
    let Some(last) = position(last) else { return Vec::new() };
    let mut readings = Vec::new();
    if let Some((base, line)) = rest.rsplit_once(':')
        && let Some(line) = position(line)
        && !base.is_empty()
    {
        readings.push((base, line, Some(last)));
    }
    if !rest.is_empty() {
        readings.push((rest, last, None));
    }
    readings
}

fn position(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|n| *n > 0)
}

