//! External launch arguments and the second-instance request queue.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Guarded by WindowsState's mutex. One worker drains requests in arrival order.
#[derive(Default)]
pub struct Queue {
    requests: VecDeque<(Vec<String>, String)>,
    ready: bool,
    running: bool,
}

impl Queue {
    pub fn push(&mut self, args: Vec<String>, cwd: String) -> bool {
        self.requests.push_back((args, cwd));
        self.start()
    }

    pub fn ready(&mut self) -> bool {
        self.ready = true;
        self.start()
    }

    fn start(&mut self) -> bool {
        if self.ready && !self.running && !self.requests.is_empty() {
            self.running = true;
            true
        } else {
            false
        }
    }

    pub fn next(&mut self) -> Option<(Vec<String>, String)> {
        let request = self.requests.pop_front();
        if request.is_none() {
            self.running = false;
        }
        request
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub path: Option<PathBuf>,
    pub file: Option<PathBuf>,
    pub position: Option<(u32, u32)>,
}

/// The desktop action sends a standalone flag, not a modifier for opening a path.
pub(super) fn requests_new_window(args: &[String]) -> bool {
    matches!(args, [_, flag] if flag == "--new-window")
}

/// Preserve the application's `diff` subcommand; a non-leading `diff` remains a path.
pub fn diff_paths(args: &[String], cwd: &Path) -> Option<Vec<PathBuf>> {
    if args.get(1).map(String::as_str) != Some("diff") {
        return None;
    }
    let mut paths = Vec::new();
    let mut args = args.iter().skip(2);
    let mut positional = false;
    while let Some(arg) = args.next() {
        if !positional && arg == "--" {
            positional = true;
        } else if !positional && matches!(arg.as_str(), "--line" | "--column") {
            args.next();
        } else if !arg.is_empty() && (positional || !arg.starts_with('-')) {
            paths.push(absolute(cwd, Path::new(arg)));
        }
    }
    Some(paths)
}

pub fn parse(args: &[String], cwd: &Path) -> Result<Request, String> {
    let (mut path, mut file, mut line, mut column) = (None, None, None, None);
    let mut positional = false;
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        if !positional && arg == "--" {
            positional = true;
            continue;
        }
        let (flag, inline) = arg.split_once('=').map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        if !positional && matches!(flag, "--file" | "--line" | "--column") {
            let value = inline
                .or_else(|| args.next().map(String::as_str))
                .filter(|s| !s.is_empty() && !s.starts_with("--"))
                .ok_or_else(|| format!("{flag} requires a value"))?;
            match flag {
                "--file" => {
                    if file.replace(PathBuf::from(value)).is_some() {
                        return Err("--file may only be supplied once".into());
                    }
                }
                "--line" => line = coordinate(flag, value)?,
                "--column" => column = coordinate(flag, value)?,
                _ => unreachable!(),
            }
        } else if !arg.is_empty() && (positional || (!arg.starts_with('-') && !arg.starts_with("psn_"))) {
            // Preserve ordinary CLI opening: the first positional path is the target.
            if path.is_none() {
                path = Some(absolute(cwd, Path::new(arg)));
            }
        }
    }
    let base = path.as_deref().filter(|p| p.is_dir()).unwrap_or(cwd);
    let file = file.map(|p| absolute(base, &p));
    Ok(Request { path, file, position: line.map(|l| (l - 1, column.unwrap_or(1) - 1)) })
}

fn absolute(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() { path.to_owned() } else { base.join(path) }
}

fn coordinate(flag: &str, value: &str) -> Result<Option<u32>, String> {
    // Unity supplies 0/-1 when an asset has no source position.
    match value.parse::<i64>() {
        Ok(-1 | 0) => Ok(None),
        Ok(n @ 1..=4294967295) => Ok(Some(n as u32)),
        _ => Err(format!("{flag} expects a 1-based position (or 0/-1 for an unknown position)")),
    }
}

