//! Project-scoped GitHub CLI (`gh`) account selection and opt-in `GH_TOKEN` injection.
//!
//! Each project may pin a GitHub login in `vcs.github.account` (`.openidea/settings.toml`) or
//! leave it empty (`Automatic`). `Automatic` leaves `gh`'s own behaviour untouched—no `GH_TOKEN`
//! is injected into [`ide_core::project_env`] and opening a project makes no GitHub API calls.
//! When the user inspects GitHub settings or Pull Requests with multiple `gh` keyring accounts,
//! Rebasing probes the repository remote (`owner/repo`) to suggest a matching non-active account
//! ("Use <login> for this project"). Only when an account is explicitly chosen does Rebasing
//! resolve its token into [`ide_core::project_env`].

use crate::Project;
use ide_core::cli_process::{CliTool, Decoding};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const AMBIENT_GH_VARS: [&str; 3] = ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"];
const GH_TOOL: CliTool = CliTool::new("gh", Decoding::Utf8Lossy);
const LOCAL_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
const CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// An authenticated `github.com` account stored in GitHub CLI (`gh`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GhAuthAccount {
    pub login: String,
    pub active: bool,
}

/// GitHub CLI accounts available on this machine and which one applies to the project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GhProjectAccountStatus {
    pub gh_installed: bool,
    pub accounts: Vec<GhAuthAccount>,
    /// Value of `vcs.github.account` (`""` = Automatic).
    pub configured_account: String,
    /// Account login currently used (`configured_account` if signed in, else `gh`'s active account).
    pub effective_account: Option<String>,
    /// Non-active `gh` account with access to this project's GitHub remote when `configured_account` is empty.
    pub suggested_account: Option<String>,
}

#[derive(Clone)]
struct CachedAutoAccount {
    login: Option<String>,
    at: Instant,
}

type AutoCacheMap = HashMap<(String, Vec<String>), CachedAutoAccount>;
static AUTO_CACHE: LazyLock<Mutex<AutoCacheMap>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn is_valid_github_login(login: &str) -> bool {
    let bytes = login.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 39
        && bytes[0].is_ascii_alphanumeric()
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
}

fn find_gh_executable() -> Option<PathBuf> {
    ide_core::tool_path::find_gh_executable()
}

fn clean_gh_command(program: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(std::env::temp_dir())
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0");
    // Strip ambient tokens by setting empty then removing after `prepare`: `CliTool::run` calls
    // `ide_core::process::prepare`, which skips keys already present in `cmd.get_envs()`.
    for key in AMBIENT_GH_VARS {
        cmd.env_remove(key);
    }
    cmd
}

fn gh_token_for_account(program: &Path, login: &str) -> Option<String> {
    if !is_valid_github_login(login) {
        return None;
    }
    let cmd = clean_gh_command(program, &["auth", "token", "--hostname", "github.com", "--user", login]);
    let out = GH_TOOL.run(cmd, LOCAL_TIMEOUT, None).ok().filter(|o| o.success)?;
    let token = out.stdout.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

/// Access level of an account for a specific `owner/repo` on `github.com`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RepoAccess {
    None = 0,
    Read = 1,
    Push = 2,
}

fn probe_repo_access(program: &Path, token: &str, owner: &str, name: &str) -> RepoAccess {
    let endpoint = format!("repos/{owner}/{name}");
    let mut cmd =
        clean_gh_command(program, &["api", "--hostname", "github.com", &endpoint, "--jq", ".permissions.push"]);
    cmd.env("GH_TOKEN", token);
    let Ok(out) = GH_TOOL.run(cmd, PROBE_TIMEOUT, None) else {
        return RepoAccess::None;
    };
    if !out.success {
        return RepoAccess::None;
    }
    if out.stdout.trim() == "true" { RepoAccess::Push } else { RepoAccess::Read }
}

fn pick_best_account(candidates: &[(GhAuthAccount, RepoAccess)]) -> Option<(&GhAuthAccount, bool)> {
    let active_access =
        candidates.iter().find(|(a, _)| a.active).map(|(_, access)| *access).unwrap_or(RepoAccess::None);
    // Prefer higher RepoAccess; break ties in favor of the globally active account.
    let (best, best_access) = candidates.iter().max_by_key(|(acc, access)| (*access, acc.active))?;
    if *best_access == RepoAccess::None {
        // Nobody could reach the repo (offline or SSO required): keep the active account.
        return candidates.iter().find(|(a, _)| a.active).or_else(|| candidates.first()).map(|(a, _)| (a, false));
    }
    let auto_detected = !best.active && *best_access > active_access;
    Some((best, auto_detected))
}

/// Parses `github.com` `(owner, repo)` from HTTPS, SSH, or SCP-style remote URLs.
pub(crate) fn parse_github_owner_repo(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let path = if let Some(rest) =
        url.strip_prefix("https://github.com/").or_else(|| url.strip_prefix("http://github.com/"))
    {
        rest
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        rest.strip_prefix("git@github.com/").or_else(|| rest.strip_prefix("github.com/"))?
    } else {
        url.strip_prefix("git@github.com:")?
    };
    let path = path.trim_matches('/');
    let (owner, rest) = path.split_once('/')?;
    let repo = rest.split('/').next()?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((owner.to_owned(), repo.to_owned()))
}

fn primary_github_repo(project: &Project) -> Option<(String, String)> {
    let repos = project.repos();
    let mut ordered = Vec::new();
    if let Some(primary) = repos.primary() {
        ordered.push(primary);
    }
    for repo in repos.all() {
        if ordered.first().is_none_or(|p| p.root() != repo.root()) {
            ordered.push(repo);
        }
    }
    for repo in ordered {
        let Ok(mut remotes) = repo.remotes() else { continue };
        remotes.sort_by_key(|r| r.name != "origin");
        for remote in remotes {
            let url = remote.resolved_url.as_deref().unwrap_or(&remote.url);
            if let Some(coords) = parse_github_owner_repo(url) {
                return Some(coords);
            }
        }
    }
    None
}

fn auto_detect_account(program: &Path, accounts: &[GhAuthAccount], owner: &str, repo: &str) -> Option<(String, bool)> {
    // Fast path: the repository owner matches one of the signed-in accounts directly.
    if let Some(matched) = accounts.iter().find(|a| a.login.eq_ignore_ascii_case(owner)) {
        return Some((matched.login.clone(), !matched.active));
    }
    let key_repo = format!("{}/{}", owner.to_ascii_lowercase(), repo.to_ascii_lowercase());
    let key_logins: Vec<String> = accounts.iter().map(|a| format!("{}:{}", a.login, a.active)).collect();
    let cache_key = (key_repo, key_logins);
    if let Some(cached) = AUTO_CACHE.lock().get(&cache_key).cloned()
        && cached.at.elapsed() < CACHE_TTL
    {
        if let Some(login) = cached.login {
            let is_active = accounts.iter().any(|a| a.login == login && a.active);
            return Some((login, !is_active));
        }
        return None;
    }

    let tokens: Vec<(GhAuthAccount, Option<String>)> =
        accounts.iter().map(|acc| (acc.clone(), gh_token_for_account(program, &acc.login))).collect();
    let results: Vec<(GhAuthAccount, RepoAccess)> = std::thread::scope(|s| {
        let handles: Vec<_> = tokens
            .into_iter()
            .map(|(acc, token)| {
                s.spawn(move || {
                    let access = match token {
                        Some(tok) => probe_repo_access(program, &tok, owner, repo),
                        None => RepoAccess::None,
                    };
                    (acc, access)
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let picked = pick_best_account(&results).map(|(acc, auto)| (acc.login.clone(), auto));
    AUTO_CACHE
        .lock()
        .insert(cache_key, CachedAutoAccount { login: picked.as_ref().map(|(l, _)| l.clone()), at: Instant::now() });
    picked
}

/// Returns `(gh_installed, authenticated_accounts)` for `github.com` from `gh auth status`,
/// ignoring ambient token environment variables so keyring accounts remain visible.
fn gh_authenticated_accounts() -> (bool, Vec<GhAuthAccount>) {
    let Some(program) = find_gh_executable() else {
        return (false, Vec::new());
    };
    let run_gh = |args: &[&str]| -> Option<std::process::Output> {
        let mut command = Command::new(&program);
        ide_core::process::prepare(&mut command);
        command
            .args(args)
            .envs(ide_core::process::shell_env())
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("NO_COLOR", "1");
        for name in AMBIENT_GH_VARS {
            command.env_remove(name);
        }
        command.output().ok()
    };
    if let Some(output) = run_gh(&["auth", "status", "--json", "hosts"]) {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(accounts) = parse_gh_auth_status_json(&stdout) {
            return (true, accounts);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.contains("unknown flag: --json") {
            return (true, Vec::new());
        }
    }
    let fallback = run_gh(&["auth", "status", "--hostname", "github.com"])
        .map(|out| format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
        .map(|text| parse_gh_auth_status_text(&text))
        .unwrap_or_default();
    (true, fallback)
}

fn parse_gh_auth_status_json(text: &str) -> Option<Vec<GhAuthAccount>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry {
        #[serde(default)]
        state: Option<String>,
        #[serde(default)]
        active: bool,
        #[serde(default)]
        login: String,
        #[serde(default)]
        token_source: Option<String>,
    }
    #[derive(Deserialize)]
    struct Response {
        #[serde(default)]
        hosts: std::collections::BTreeMap<String, Vec<Entry>>,
    }
    let parsed: Response = serde_json::from_str(text.trim()).ok()?;
    let mut accounts: Vec<GhAuthAccount> = Vec::new();
    if let Some(entries) = parsed.hosts.get("github.com") {
        for entry in entries {
            let login = entry.login.trim();
            if login.is_empty() {
                continue;
            }
            if entry.state.as_deref().is_some_and(|s| s != "success") {
                continue;
            }
            // Tokens from the environment (`GH_TOKEN`, `GITHUB_TOKEN`, …) are not keyring accounts.
            if entry.token_source.as_deref().is_some_and(|source| source.ends_with("_TOKEN") || source == "env") {
                continue;
            }
            if let Some(existing) = accounts.iter_mut().find(|a| a.login == login) {
                existing.active |= entry.active;
            } else {
                accounts.push(GhAuthAccount { login: login.to_owned(), active: entry.active });
            }
        }
    }
    Some(accounts)
}

fn parse_gh_auth_status_text(text: &str) -> Vec<GhAuthAccount> {
    let mut accounts: Vec<GhAuthAccount> = Vec::new();
    let mut current: Option<usize> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((_, rest)) = trimmed.split_once("Logged in to github.com account ") {
            let login = rest.split_whitespace().next().unwrap_or("").trim();
            current = None;
            if !login.is_empty() && !rest.contains("_TOKEN") {
                if let Some(idx) = accounts.iter().position(|a| a.login == login) {
                    current = Some(idx);
                } else {
                    accounts.push(GhAuthAccount { login: login.to_owned(), active: false });
                    current = Some(accounts.len() - 1);
                }
            }
        } else if trimmed.starts_with("- Active account: true")
            && let Some(idx) = current
        {
            accounts[idx].active = true;
        }
    }
    accounts
}

/// Resolves global status when no project is open.
pub fn global_status(configured_account: String) -> GhProjectAccountStatus {
    let configured_account = configured_account.trim().to_owned();
    let (gh_installed, accounts) = gh_authenticated_accounts();
    let effective_account = if !configured_account.is_empty() {
        accounts.iter().any(|a| a.login == configured_account).then(|| configured_account.clone())
    } else {
        accounts.iter().find(|a| a.active).or_else(|| accounts.first()).map(|a| a.login.clone())
    };
    GhProjectAccountStatus { gh_installed, accounts, configured_account, effective_account, suggested_account: None }
}

/// Applies the project's explicit `vcs.github.account` setting to [`ide_core::project_env`]
/// without making any network requests. `Automatic` (`""`) clears any injected `GH_TOKEN` so
/// processes use `gh`'s own behaviour.
pub fn apply_to_project(project: &Project) {
    if project.light || !project.is_trusted() {
        clear_project_env(project);
        return;
    }
    let configured_account = project.settings.effective().vcs.github.account.trim().to_owned();
    if configured_account.is_empty() {
        set_project_token(project, None);
        return;
    }
    let token = find_gh_executable().and_then(|program| gh_token_for_account(&program, &configured_account));
    set_project_token(project, token);
}

/// Applies the project's explicit account setting and returns the full account status,
/// probing the project's GitHub remote to suggest a matching non-active `gh` account when
/// `vcs.github.account` is `Automatic` (`""`) and multiple `gh` accounts are signed in.
pub fn project_status(project: &Project) -> GhProjectAccountStatus {
    let configured_account = project.settings.effective().vcs.github.account.trim().to_owned();
    if project.light || !project.is_trusted() {
        clear_project_env(project);
        return GhProjectAccountStatus { configured_account, ..GhProjectAccountStatus::default() };
    }
    apply_to_project(project);
    let Some(program) = find_gh_executable() else {
        return GhProjectAccountStatus { configured_account, ..GhProjectAccountStatus::default() };
    };
    let (gh_installed, accounts) = gh_authenticated_accounts();
    let active_login = accounts.iter().find(|a| a.active).or_else(|| accounts.first()).map(|a| a.login.clone());

    let effective_account = if !configured_account.is_empty() {
        accounts.iter().any(|a| a.login == configured_account).then(|| configured_account.clone())
    } else {
        active_login
    };

    let suggested_account = if configured_account.is_empty() && accounts.len() >= 2 {
        primary_github_repo(project)
            .and_then(|(owner, repo)| auto_detect_account(&program, &accounts, &owner, &repo))
            .and_then(|(login, non_active_match)| non_active_match.then_some(login))
    } else {
        None
    };

    GhProjectAccountStatus { gh_installed, accounts, configured_account, effective_account, suggested_account }
}

fn set_project_token(project: &Project, token: Option<String>) {
    let os_tok = token.map(std::ffi::OsString::from);
    ide_core::project_env::set_github_token(&project.root, os_tok);
}

pub fn clear_project_env(project: &Project) {
    ide_core::project_env::remove_all(&project.root);
}

