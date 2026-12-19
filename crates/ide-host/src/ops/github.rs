//! GitHub pull requests (`ide-github`, through the `gh` CLI) for the project of the window.
//!
//! Runs on the project host (`Host` locally, `openidea-server` in a remote window) so remote
//! SSH / WSL / dev-container projects use the remote host's `gh` CLI, repository, and
//! project-scoped `GH_TOKEN`.

use super::{Channel, blocking};
use crate::Host;
use ide_command::command;
use ide_core::{IdeError, IdeResult, RequestId};
use ide_github::{GhAccountRepos, GhApiRequest, GhAvailability, PrDiffRevisions, PrListQuery, PullRequestSummary};
use std::path::{Path, PathBuf};

/// The working directory of gh: the project repository `repo` names, else the project's
/// primary repository (a folder holding several repositories is not one itself).
fn root(host: &Host, window: &str, repo: Option<PathBuf>) -> IdeResult<PathBuf> {
    let project = host.project(window)?;
    if !project.git_enabled() {
        return Err(IdeError::unavailable("Git integration is disabled in Settings › Version Control › Git"));
    }
    let repos = project.repos();
    match repo {
        Some(at) => match repos.at_root(&at) {
            Some(r) => Ok(r.root().to_path_buf()),
            None => Err(IdeError::unavailable(format!("{} is not a git repository of the project", at.display()))),
        },
        None => Ok(repos.primary().map_or_else(|| project.root.clone(), |r| r.root().to_path_buf())),
    }
}

/// Emits `VcsChanged` after checking out a pull request.
fn vcs_changed(host: &Host, window: &str, root: &Path) {
    if let Ok(p) = host.project(window) {
        p.sink.emit(ide_core::IdeEvent::VcsChanged { root: ide_core::IpcPath(root.to_path_buf()) });
    }
}

/// The repositories of the account gh is signed in to ("Get from Version Control" › GitHub); needs no project.
#[command(trust = outside_restricted)]
pub async fn gh_account_repos() -> IdeResult<GhAccountRepos> {
    blocking(|| Ok(ide_github::account_repositories())).await
}

#[command(trust = trusted)]
pub async fn gh_availability(host: &Host, window: &str, repo: Option<PathBuf>) -> IdeResult<GhAvailability> {
    let project = host.project(window)?;
    let root = root(host, window, repo)?;
    blocking(move || {
        crate::github_auth::apply_to_project(&project);
        Ok(ide_github::availability(&root))
    })
    .await
}

#[command(trust = trusted)]
pub async fn gh_pr_list(
    host: &Host,
    window: &str,
    repo: Option<PathBuf>,
    query: PrListQuery,
) -> IdeResult<Vec<PullRequestSummary>> {
    let root = root(host, window, repo)?;
    blocking(move || ide_github::list(&root, &query)).await
}

#[command(trust = trusted)]
pub async fn gh_pr_checkout(
    host: &Host,
    window: &str,
    repo: Option<PathBuf>,
    request: RequestId,
    number: u32,
    on_output: Channel<String>,
) -> IdeResult<()> {
    let root = root(host, window, repo)?;
    let cancel = host.begin_request(request);
    let dir = root.clone();
    let result = blocking(move || {
        ide_github::checkout(&dir, number, &cancel, &|line| {
            let _ = on_output.send(line);
        })
    })
    .await;
    host.end_request(request);
    vcs_changed(host, window, &root);
    result
}

/// A GitHub GraphQL / REST call through `gh api`; returns the response body.
#[command(trust = trusted)]
pub async fn gh_api(host: &Host, window: &str, repo: Option<PathBuf>, request: GhApiRequest) -> IdeResult<String> {
    let root = root(host, window, repo)?;
    blocking(move || ide_github::api(&root, &request)).await
}

/// Fetches what is missing to diff a pull request locally; returns the revisions to compare.
#[command(trust = trusted)]
#[allow(clippy::too_many_arguments)]
pub async fn gh_pr_prepare_diff(
    host: &Host,
    window: &str,
    repo: Option<PathBuf>,
    request: RequestId,
    number: u32,
    head_oid: String,
    base_oid: String,
    base_ref: String,
    name_with_owner: String,
    on_output: Channel<String>,
) -> IdeResult<PrDiffRevisions> {
    let root = root(host, window, repo)?;
    let git = host.project(window)?.git_executable();
    let cancel = host.begin_request(request);
    let result = blocking(move || {
        let output = |line: String| {
            let _ = on_output.send(line);
        };
        ide_vcs::with_git_executable(git.as_deref(), || {
            ide_github::prepare_diff(&root, number, &head_oid, &base_oid, &base_ref, &name_with_owner, &cancel, &output)
        })
    })
    .await;
    host.end_request(request);
    result
}

ide_command::domain!(
    github:
    gh_account_repos,
    gh_api,
    gh_availability,
    gh_pr_checkout,
    gh_pr_list,
    gh_pr_prepare_diff,
);

