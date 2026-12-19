//! Projects on pypi.org: one project from its JSON API (`/pypi/<name>/json`), and the names
//! of all of them from the Simple index, cached to answer searches (PyPI has no search API).
use ide_core::{CancellationToken, IdeError, IdeResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PypiPackage {
    /// The name as PyPI spells it.
    pub name: String,
    pub summary: String,
    /// The newest release that is not a pre-release; empty when every release is yanked.
    pub latest: String,
    /// Releases with files to install, most recently uploaded first; yanked ones left out.
    pub versions: Vec<String>,
    /// The project's long description (usually its README).
    pub description: String,
    /// Whether `description` is Markdown; otherwise reStructuredText or plain text.
    pub markdown: bool,
    /// The project's web links (Homepage, Documentation, Source, …); `http(s)` only.
    pub links: Vec<PypiLink>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
pub struct PypiLink {
    pub label: String,
    pub url: String,
}

/// The JSON API URL of a project; `None` unless `name` is a valid distribution name (PEP 508).
pub fn project_url(name: &str) -> Option<String> {
    let edge = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
    let bytes = name.as_bytes();
    (name.len() <= 128
        && edge(bytes.first())
        && edge(bytes.last())
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(b)))
    .then(|| format!("https://pypi.org/pypi/{name}/json"))
}

pub fn parse_project(json: &str) -> Option<PypiPackage> {
    #[derive(Deserialize)]
    struct Project {
        info: Info,
        #[serde(default)]
        releases: std::collections::BTreeMap<String, Vec<File>>,
    }
    #[derive(Deserialize)]
    struct Info {
        name: String,
        summary: Option<String>,
        version: String,
        #[serde(default)]
        yanked: bool,
        description: Option<String>,
        description_content_type: Option<String>,
        home_page: Option<String>,
        project_urls: Option<std::collections::BTreeMap<String, String>>,
    }
    #[derive(Deserialize)]
    struct File {
        #[serde(default)]
        yanked: bool,
        #[serde(default)]
        upload_time_iso_8601: String,
    }
    let project: Project = serde_json::from_str(json).ok()?;
    // ponytail: ordered by upload time, not PEP 440, so a backport released after a newer
    // major sorts above it. Parse the versions if that order turns out to matter.
    let mut releases: Vec<(String, String)> = project
        .releases
        .into_iter()
        .filter(|(_, files)| files.iter().any(|f| !f.yanked))
        .map(|(version, files)| (files.into_iter().map(|f| f.upload_time_iso_8601).min().unwrap_or_default(), version))
        .collect();
    releases.sort_unstable_by(|a, b| b.cmp(a));
    let info = project.info;
    let web = |url: &str| url.starts_with("https://") || url.starts_with("http://");
    let mut links: Vec<(String, String)> = info.home_page.into_iter().map(|url| ("Homepage".to_owned(), url)).collect();
    // Sorted by label: serde_json's map doesn't keep the declared order.
    links.extend(info.project_urls.unwrap_or_default());
    let mut links: Vec<PypiLink> = links
        .into_iter()
        .map(|(label, url)| PypiLink { label: label.trim().to_owned(), url: url.trim().to_owned() })
        .filter(|l| !l.label.is_empty() && web(&l.url))
        .collect();
    let mut seen = std::collections::HashSet::new();
    links.retain(|l| seen.insert(l.url.trim_end_matches('/').to_owned()));
    Some(PypiPackage {
        name: info.name,
        summary: info.summary.unwrap_or_default(),
        latest: if info.yanked { String::new() } else { info.version },
        versions: releases.into_iter().map(|(_, version)| version).collect(),
        description: info.description.unwrap_or_default(),
        markdown: info
            .description_content_type
            .is_some_and(|t| t.trim_start().to_ascii_lowercase().starts_with("text/markdown")),
        links,
    })
}

/// The Simple index; with [`SIMPLE_INDEX_ACCEPT`] it answers in JSON (PEP 691).
pub const SIMPLE_INDEX_URL: &str = "https://pypi.org/simple/";
pub const SIMPLE_INDEX_ACCEPT: &str = "application/vnd.pypi.simple.v1+json";

const NAMES_TTL: Duration = Duration::from_secs(24 * 3600);
const NAMES_FAILURE_TTL: Duration = Duration::from_secs(60);
/// How long downloading the names (about 10 MB) may take.
const NAMES_DOWNLOAD_LIMIT: Duration = Duration::from_secs(180);
/// How long the first download goes on with no search waiting for it: typing cancels one search
/// and starts the next a moment later.
const NAMES_UNWANTED_AFTER: Duration = Duration::from_secs(10);

/// How PyPI compares names (PEP 503): case and runs of `-`, `_`, `.` don't matter.
pub fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// The project names of a Simple index response, one per line.
pub fn parse_simple_index(json: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Index<'a> {
        #[serde(borrow)]
        projects: Vec<Project<'a>>,
    }
    #[derive(Deserialize)]
    struct Project<'a> {
        #[serde(borrow)]
        name: Cow<'a, str>,
    }
    let index: Index = serde_json::from_str(json).ok()?;
    let mut names = String::with_capacity(index.projects.len() * 16);
    for project in index.projects.iter().filter(|p| !p.name.is_empty() && !p.name.contains(['\n', '\r'])) {
        names.push_str(&project.name);
        names.push('\n');
    }
    Some(names)
}

/// Every project name on PyPI, searchable.
pub struct NameIndex {
    /// One name per line, as PyPI spells it.
    names: String,
    /// The same lines, [`normalize`]d.
    normalized: String,
}

impl NameIndex {
    pub fn new(names: String) -> Self {
        let mut normalized = String::with_capacity(names.len());
        for name in names.lines() {
            normalized.push_str(&normalize(name));
            normalized.push('\n');
        }
        Self { names, normalized }
    }

    /// Up to `limit` names containing `query`: the exact name, then names that start with it
    /// and a separator (`flask-…`), then other names that start with it, then the rest;
    /// shorter names first within each.
    pub fn search(&self, query: &str, limit: usize, cancel: &CancellationToken) -> IdeResult<Vec<String>> {
        let query = normalize(query.trim());
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let mut found: Vec<(u8, usize, &str)> = Vec::new();
        for (i, (normalized, name)) in self.normalized.lines().zip(self.names.lines()).enumerate() {
            if i % 65_536 == 0 && cancel.is_cancelled() {
                return Err(IdeError::cancelled());
            }
            let Some(at) = normalized.find(&query) else { continue };
            let rank = match normalized.as_bytes().get(query.len()) {
                _ if at > 0 => 3,
                None => 0,
                Some(b'-') => 1,
                Some(_) => 2,
            };
            found.push((rank, normalized.len(), name));
        }
        if found.len() > limit {
            found.select_nth_unstable(limit);
            found.truncate(limit);
        }
        found.sort_unstable();
        Ok(found.into_iter().map(|(_, _, name)| name.to_owned()).collect())
    }
}

/// Downloads the Simple index's JSON, giving up when the token is cancelled.
pub type Fetch = Arc<dyn Fn(&CancellationToken) -> IdeResult<String> + Send + Sync>;

struct Names {
    index: Arc<NameIndex>,
    /// When to download again.
    until: SystemTime,
}

#[derive(Default)]
struct Downloads {
    running: bool,
    /// Searches waiting for the names, and since when none has.
    waiting: usize,
    idle_since: Option<Instant>,
}

/// PyPI's project names, kept in `file` and in memory. With no copy, searches wait for one
/// download in the background, each for as long as its own request lives; the download stops
/// once no search has waited for it for a while. A day-old copy keeps answering while it is
/// downloaded again in the background.
pub struct NameCache {
    file: PathBuf,
    names: Mutex<Option<Names>>,
    /// The last download that failed with no copy to fall back on, and when it failed.
    failed: Mutex<Option<(SystemTime, IdeError)>>,
    downloads: Mutex<Downloads>,
    /// How long a download may run, and how long it runs on with no search waiting for it.
    limit: Duration,
    unwanted_after: Duration,
}

impl NameCache {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            file: directory.join("pypi-names.txt"),
            names: Mutex::default(),
            failed: Mutex::default(),
            downloads: Mutex::default(),
            limit: NAMES_DOWNLOAD_LIMIT,
            unwanted_after: NAMES_UNWANTED_AFTER,
        }
    }

    /// The names: from memory or the cache file, downloaded with `fetch` when there is none.
    pub fn index(self: &Arc<Self>, cancel: &CancellationToken, fetch: Fetch) -> IdeResult<Arc<NameIndex>> {
        if let Some((index, stale)) = self.copy() {
            if stale {
                self.start(&fetch, true);
            }
            return Ok(index);
        }
        let _waiting = Waiting::new(self);
        loop {
            if let Some((index, _)) = self.copy() {
                return Ok(index);
            }
            if let Some(error) = self.failure() {
                return Err(error);
            }
            if cancel.is_cancelled() {
                return Err(IdeError::cancelled());
            }
            // A search that comes while the names are downloaded waits for that download.
            self.start(&fetch, false);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Downloads the names on another thread unless that is already being done. A `refresh` runs
    /// to the end; a first download stops once no search wants it.
    fn start(self: &Arc<Self>, fetch: &Fetch, refresh: bool) {
        let mut downloads = self.downloads.lock();
        if downloads.running {
            return;
        }
        downloads.running = true;
        let (this, fetch) = (self.clone(), fetch.clone());
        std::thread::spawn(move || {
            let token = CancellationToken::new();
            let (done, finished) = std::sync::mpsc::channel::<()>();
            let watchdog = std::thread::spawn({
                let (this, token) = (this.clone(), token.clone());
                move || this.watch(&token, refresh, &finished)
            });
            let downloaded = fetch(&token);
            drop(done);
            let stopped = watchdog.join().unwrap_or(None);
            match (downloaded, stopped) {
                (Ok(json), _) => this
                    .store(parse_simple_index(&json).ok_or_else(|| IdeError::internal("invalid PyPI index response"))),
                // Nobody wants it: the next search starts again.
                (Err(_), Some(Stop::Unwanted)) => {}
                (Err(_), Some(Stop::TimedOut)) => this.store(Err(IdeError::new(
                    ide_core::error::ErrorKind::TimedOut,
                    "downloading the PyPI package names took too long",
                ))),
                (Err(error), None) => this.store(Err(error)),
            }
            this.downloads.lock().running = false;
        });
    }

    /// Cancels `token` when the download takes too long or, unless it is a refresh, when no search
    /// has waited for it for a while; returns when `finished` closes.
    fn watch(&self, token: &CancellationToken, refresh: bool, finished: &Receiver<()>) -> Option<Stop> {
        let started = Instant::now();
        while finished.recv_timeout(Duration::from_millis(20)) == Err(RecvTimeoutError::Timeout) {
            let stop = if started.elapsed() >= self.limit {
                Stop::TimedOut
            } else if let Downloads { waiting: 0, idle_since: Some(since), .. } = *self.downloads.lock()
                && !refresh
                && since.elapsed() >= self.unwanted_after
            {
                Stop::Unwanted
            } else {
                continue;
            };
            token.cancel();
            let _ = finished.recv();
            return Some(stop);
        }
        None
    }

    /// Keeps downloaded names, or the error; a failure keeps the old copy, and is not retried for a
    /// while, counted from when the download gave up.
    fn store(&self, downloaded: IdeResult<String>) {
        let finished = SystemTime::now();
        match downloaded {
            Ok(names) => {
                // The file is replaced whole, so a crash or a full disk never leaves part of it.
                let temporary = self.file.with_extension("tmp");
                let written = self.file.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok())
                    && std::fs::write(&temporary, &names).is_ok();
                let index = Arc::new(NameIndex::new(names));
                *self.names.lock() = Some(Names { index, until: finished + NAMES_TTL });
                *self.failed.lock() = None;
                // Not fatal: the names are still served from memory.
                if !written || std::fs::rename(&temporary, &self.file).is_err() {
                    let _ = std::fs::remove_file(&temporary);
                }
            }
            Err(error) => match self.names.lock().as_mut() {
                Some(old) => old.until = finished + NAMES_FAILURE_TTL,
                None => *self.failed.lock() = Some((finished, error)),
            },
        }
    }

    /// The last download's error, while it is recent.
    fn failure(&self) -> Option<IdeError> {
        let failed = self.failed.lock();
        let (at, error) = failed.as_ref()?;
        SystemTime::now().duration_since(*at).is_ok_and(|age| age < NAMES_FAILURE_TTL).then(|| error.clone())
    }

    /// The names in memory or, the first time, in the cache file, and whether they are a day old.
    fn copy(&self) -> Option<(Arc<NameIndex>, bool)> {
        let mut names = self.names.lock();
        if names.is_none()
            && let Ok(text) = std::fs::read_to_string(&self.file)
        {
            let written = std::fs::metadata(&self.file).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            *names = Some(Names { index: Arc::new(NameIndex::new(text)), until: written + NAMES_TTL });
        }
        names.as_ref().map(|n| (n.index.clone(), SystemTime::now() >= n.until))
    }
}

enum Stop {
    TimedOut,
    Unwanted,
}

/// A search waiting for the names.
struct Waiting<'a>(&'a NameCache);

impl<'a> Waiting<'a> {
    fn new(cache: &'a NameCache) -> Self {
        cache.downloads.lock().waiting += 1;
        Self(cache)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut downloads = self.0.downloads.lock();
        downloads.waiting -= 1;
        if downloads.waiting == 0 {
            downloads.idle_since = Some(Instant::now());
        }
    }
}

