//! POSIX shell command lines for the remote side.

use std::collections::BTreeMap;

/// Quotes `s` for a POSIX shell (`'…'`, with `'\''` for quotes inside).
pub fn quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@%".contains(&b)) {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// `script` as the command of an exec request, run by POSIX `sh` whatever the account's login
/// shell is. sshd hands every exec request to the login shell, and fish (like csh) rejects POSIX
/// syntax such as `if …; then`, `${VAR:-}`, `X=$(…)` or a glob that matches nothing; `sh -c`
/// with the script as one argument is a plain command to every shell.
pub fn posix_command(script: &str) -> String {
    format!("sh -c {}", login_shell_quote(script))
}

/// Single-quotes `s` so that POSIX shells and fish read the same text. Inside `'…'` fish still
/// takes `\\` and `\'` as escapes, so quotes and backslashes are written outside the quotes, where
/// every shell reads `\'` and `\\` alike.
fn login_shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\'' => out.push_str(r"'\''"),
            '\\' => out.push_str(r"'\\'"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}


/// `cd <cwd> && exec env K=V … <program> <args…>`. A program starting with `~/`
/// is left to the shell's tilde expansion.
pub fn command_line(cwd: Option<&str>, env: &BTreeMap<String, String>, program: &str, args: &[String]) -> String {
    let mut s = String::new();
    if let Some(dir) = cwd.filter(|d| !d.is_empty()) {
        s.push_str("cd ");
        s.push_str(&tilde_quote(dir));
        s.push_str(" && ");
    }
    s.push_str("exec ");
    if !env.is_empty() {
        s.push_str("env");
        for (k, v) in env {
            s.push(' ');
            s.push_str(&quote(&format!("{k}={v}")));
        }
        s.push(' ');
    }
    s.push_str(&tilde_quote(program));
    for a in args {
        s.push(' ');
        s.push_str(&quote(a));
    }
    s
}

/// [`quote`], except that a leading `~/` stays open to tilde expansion.
pub fn tilde_quote(path: &str) -> String {
    match path.strip_prefix("~/") {
        Some(rest) => format!("~/{}", quote(rest)),
        None if path == "~" => "~".into(),
        None => quote(path),
    }
}

