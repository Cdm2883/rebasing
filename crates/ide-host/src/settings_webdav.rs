//! The WebDAV collection Settings Sync keeps the IDE settings in: one file per category,
//! read with GET and written with PUT under `If-Match` (ETag) so a file another computer
//! changed is never overwritten blindly. Only the files Settings Sync owns are touched.
//! Without a repository's history, the merge base is the snapshot of the last sync, kept
//! in `dir` beside the identity it belongs to.
//!
//! The configured URL is the WebDAV *parent* directory; settings sync into an `openidea/`
//! subfolder beneath it, created on first use. This matches Tampermonkey / cc-switch and
//! works on servers (Jianguoyun) whose root is read-only: the user points at the root and
//! the app manages its own folder, rather than writing files into the root itself.

use ide_core::error::ErrorKind;
use ide_core::proxy_settings::{ProxyMode, ProxyRoute, ProxySettings};
use ide_core::{IdeError, IdeResult};
use std::future::Future;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Longest a single request may take.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);
const IDENTITY_FILE: &str = "identity.json";
const BASE_DIR: &str = "base";
/// The app's own folder beneath the configured URL, like Tampermonkey's `Tampermonkey/`.
const SYNC_DIR: &str = "openidea";

pub struct WebdavStore {
    dir: PathBuf,
    /// The configured WebDAV directory (the parent), with a trailing slash.
    base: String,
    /// The collection settings sync into: `base` plus `openidea/`, with a trailing slash.
    /// A file's URL is this plus its name.
    url: String,
    username: String,
    password: Option<String>,
}

/// What the collection holds: the files' text and their ETags (the version a PUT must match).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebdavRemote {
    pub files: BTreeMap<String, String>,
    pub etags: BTreeMap<String, String>,
    /// The files live directly in the configured directory, where versions before the
    /// `openidea/` folder wrote them; they keep syncing there.
    pub legacy: bool,
}

/// The configured directory and user the base snapshot belongs to; another pair starts over.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    url: String,
    username: String,
}

/// Runtime for this module's blocking HTTP calls.
fn block_on_net<F: Future>(future: F) -> F::Output {
    static RT: std::sync::LazyLock<tokio::runtime::Runtime> = std::sync::LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("openidea-net")
            .enable_all()
            .build()
            .expect("network runtime")
    });
    RT.block_on(future)
}

/// An HTTP client routed by the configured proxy.
fn http_client() -> IdeResult<reqwest::Client> {
    static CLIENT: parking_lot::Mutex<Option<(ProxySettings, reqwest::Client)>> = parking_lot::Mutex::new(None);
    let proxy = ide_core::proxy_settings::proxy();
    let mut cached = CLIENT.lock();
    if let Some((settings, client)) = cached.as_ref()
        && *settings == *proxy
    {
        return Ok(client.clone());
    }
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .user_agent(concat!("OpenIDEA/", env!("CARGO_PKG_VERSION")));
    builder = match proxy.mode {
        ProxyMode::None => builder.no_proxy(),
        ProxyMode::Auto => builder,
        ProxyMode::Manual => {
            let proxy = proxy.clone();
            builder.proxy(reqwest::Proxy::custom(move |url| match proxy.route(url.host_str()) {
                ProxyRoute::Via(via) => Some(via),
                ProxyRoute::Direct | ProxyRoute::System => None,
            }))
        }
    };
    let client = builder.build().map_err(|e| IdeError::internal(format!("HTTP client: {e}")))?;
    *cached = Some((proxy.as_ref().clone(), client.clone()));
    Ok(client)
}

fn net_err(e: reqwest::Error) -> IdeError {
    IdeError::invalid(format!("the WebDAV server did not answer: {e}"))
}

fn http_err(what: &str, status: u16) -> IdeError {
    if status == 401 {
        IdeError::invalid(format!("WebDAV sign-in failed (HTTP {status}): check the username and password"))
    } else if status == 403 {
        // Authenticated but refused: a permission or read-only path, not wrong credentials.
        IdeError::invalid(format!("WebDAV {what}: the server refused the operation (HTTP 403)"))
    } else {
        IdeError::invalid(format!("WebDAV {what}: HTTP {status}"))
    }
}

impl WebdavStore {
    /// The store of `url` in `dir`. `url` is the WebDAV parent directory; settings sync into
    /// an `openidea/` subfolder beneath it, created on first use. Started over for another
    /// directory or user (the base snapshot would be another repository's).
    pub fn open(dir: &Path, url: &str, username: &str, password: Option<String>) -> IdeResult<Self> {
        let mut base = url.trim().to_owned();
        if !base.ends_with('/') {
            base.push('/');
        }
        let url = format!("{base}{SYNC_DIR}/");
        let identity = Identity { url: base.clone(), username: username.to_owned() };
        if dir.exists() {
            let same = std::fs::read_to_string(dir.join(IDENTITY_FILE))
                .ok()
                .and_then(|text| serde_json::from_str::<Identity>(&text).ok())
                .is_some_and(|old| old == identity);
            if !same {
                std::fs::remove_dir_all(dir)?;
            }
        }
        std::fs::create_dir_all(dir)?;
        let text = serde_json::to_string(&identity).map_err(|e| IdeError::internal(e.to_string()))?;
        ide_vfs::write_atomic(&dir.join(IDENTITY_FILE), text.as_bytes())?;
        Ok(Self { dir: dir.to_path_buf(), base, url, username: username.to_owned(), password })
    }

    fn client(&self) -> IdeResult<reqwest::Client> {
        http_client()
    }

    fn request(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let builder = builder.timeout(NETWORK_TIMEOUT);
        if self.username.is_empty() { builder } else { builder.basic_auth(&self.username, self.password.as_deref()) }
    }

    fn file_url(&self, remote: &WebdavRemote, name: &str) -> String {
        format!("{}{name}", if remote.legacy { &self.base } else { &self.url })
    }

    async fn read(&self, client: &reqwest::Client, remote: &mut WebdavRemote, names: &[String]) -> IdeResult<()> {
        for name in names {
            let resp = self.request(client.get(self.file_url(remote, name))).send().await.map_err(net_err)?;
            let status = resp.status().as_u16();
            match status {
                200 => {
                    let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_owned);
                    let text = resp.text().await.map_err(net_err)?;
                    remote.files.insert(name.clone(), text);
                    if let Some(etag) = etag {
                        remote.etags.insert(name.clone(), etag);
                    }
                }
                404 | 409 => {}
                _ => return Err(http_err(&format!("GET {name}"), status)),
            }
        }
        Ok(())
    }

    /// Reads the named files the collection has; a missing file (or collection) is absent,
    /// not an error. Some servers (Jianguoyun) answer 409 rather than 404 when the parent
    /// collection is missing. Each present file's ETag is the version a later PUT must match.
    /// While the `openidea/` folder has none of them, settings an earlier version synced
    /// straight into the configured directory are read (and later written) there instead.
    pub fn fetch(&self, names: &[String]) -> IdeResult<WebdavRemote> {
        block_on_net(async {
            let client = self.client()?;
            let mut out = WebdavRemote::default();
            self.read(&client, &mut out, names).await?;
            if out.files.is_empty() {
                let mut legacy = WebdavRemote { legacy: true, ..WebdavRemote::default() };
                self.read(&client, &mut legacy, names).await?;
                if !legacy.files.is_empty() {
                    return Ok(legacy);
                }
            }
            Ok(out)
        })
    }

    /// The files of the last sync: the base of the next three-way merge. `None` until this
    /// store synced once with its current collection and user.
    pub fn base(&self) -> Option<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for entry in std::fs::read_dir(self.dir.join(BASE_DIR)).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            out.insert(name, std::fs::read_to_string(entry.path()).ok()?);
        }
        Some(out)
    }

    /// Writes the files that differ from `remote`, each under its ETag (`If-Match`), a new
    /// file under `If-None-Match: *`. A file that moved on since the fetch is an `OutOfSync`
    /// error, never an overwrite; the caller fetches and merges again. The `openidea/`
    /// collection is created first. On success the written files become the merge base.
    pub fn publish(&self, remote: &WebdavRemote, files: &BTreeMap<String, String>) -> IdeResult<()> {
        block_on_net(async {
            let client = self.client()?;
            if !remote.legacy {
                self.ensure_collection(&client).await?;
            }
            for (name, text) in files {
                if remote.files.get(name) == Some(text) {
                    continue;
                }
                let put = || {
                    let mut req = client.put(self.file_url(remote, name)).body(text.clone());
                    if let Some(etag) = remote.etags.get(name) {
                        req = req.header("If-Match", etag);
                    } else if !remote.files.contains_key(name) {
                        req = req.header("If-None-Match", "*");
                    }
                    self.request(req)
                };
                let resp = put().send().await.map_err(net_err)?;
                match resp.status().as_u16() {
                    200 | 201 | 204 => {}
                    412 => {
                        return Err(IdeError::new(
                            ErrorKind::OutOfSync,
                            "the settings collection changed on another computer",
                        ));
                    }
                    404 | 409 => {
                        return Err(IdeError::invalid(format!(
                            "the WebDAV server does not allow writing files at {} (HTTP {})",
                            self.file_url(remote, ""),
                            resp.status().as_u16()
                        )));
                    }
                    s => return Err(http_err(&format!("PUT {name}"), s)),
                }
            }
            Ok(())
        })?;
        self.mark_synced(files)
    }

    /// Settings › Settings Sync › Test Connection: creates the `openidea/` collection, so a
    /// server that refuses the write (a read-only path) is reported here, not only on Sync Now.
    pub fn test_connection(&self) -> IdeResult<()> {
        block_on_net(async {
            let client = self.client()?;
            self.ensure_collection(&client).await
        })
    }

    /// Makes sure the `openidea/` collection exists, creating the configured parent first if
    /// the server reports it missing (409). 405 means another computer already created it.
    async fn ensure_collection(&self, client: &reqwest::Client) -> IdeResult<()> {
        let status = self.mkcol(client, &self.url).await?;
        if status == 409 {
            Self::mkcol_result(self.mkcol(client, &self.base).await?)?;
            return Self::mkcol_result(self.mkcol(client, &self.url).await?);
        }
        Self::mkcol_result(status)
    }

    async fn mkcol(&self, client: &reqwest::Client, url: &str) -> IdeResult<u16> {
        let method = reqwest::Method::from_bytes(b"MKCOL").map_err(|e| IdeError::internal(e.to_string()))?;
        let resp = self.request(client.request(method, url)).send().await.map_err(net_err)?;
        Ok(resp.status().as_u16())
    }

    fn mkcol_result(status: u16) -> IdeResult<()> {
        match status {
            201 | 405 => Ok(()),
            // Authenticated but refused: a permission or read-only path, not wrong credentials.
            403 => Err(IdeError::invalid(
                "the WebDAV server refused to create the sync folder (HTTP 403); check that the URL points to a directory you can write to",
            )),
            409 => {
                Err(IdeError::invalid("the WebDAV parent directory does not exist; create it or use a shallower path"))
            }
            s => Err(http_err("MKCOL", s)),
        }
    }

    /// Records `files` as the merge base without writing anything to the collection.
    pub fn mark_synced(&self, files: &BTreeMap<String, String>) -> IdeResult<()> {
        let dir = self.dir.join(BASE_DIR);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        for (name, text) in files {
            ide_vfs::write_atomic(&dir.join(name), text.as_bytes())?;
        }
        Ok(())
    }
}


