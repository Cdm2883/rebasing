//! The HTTP client for the desktop shell's own requests (updates, release notes): TLS with
//! the platform's certificates, timeouts, and the proxy of System Settings › HTTP Proxy.

use ide_core::proxy_settings::{ProxyMode, ProxyRoute, ProxySettings};
use ide_core::{IdeError, IdeResult};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `builder` routed as `proxy` says: direct, the system's proxy, or the manual proxy except
/// for the "No proxy for" hosts.
pub fn with_proxy(builder: reqwest::ClientBuilder, proxy: &ProxySettings) -> reqwest::ClientBuilder {
    match proxy.mode {
        ProxyMode::Auto => builder,
        ProxyMode::None => builder.no_proxy(),
        ProxyMode::Manual => {
            let proxy = proxy.clone();
            // A custom proxy also turns off the environment's.
            builder.proxy(reqwest::Proxy::custom(move |url| match proxy.route(url.host_str()) {
                ProxyRoute::Via(via) => Some(via),
                ProxyRoute::Direct | ProxyRoute::System => None,
            }))
        }
    }
}

/// The backend's TLS configuration: ring with the operating system's trust store.
fn tls_config() -> IdeResult<rustls::ClientConfig> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let fail = |e: String| IdeError::internal(format!("TLS client: {e}"));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| fail(e.to_string()))?
        .with_platform_verifier()
        .map_err(|e| fail(e.to_string()))
        .map(|builder| builder.with_no_client_auth())
}

fn base_builder() -> IdeResult<reqwest::ClientBuilder> {
    let tls = tls_config()?;
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .connect_timeout(Duration::from_secs(30))
        .user_agent(concat!("OpenIDEA-HttpClient/", env!("CARGO_PKG_VERSION"))))
}

/// A client for `proxy`.
pub fn build(proxy: &ProxySettings) -> IdeResult<reqwest::Client> {
    let fail = |e: String| IdeError::internal(format!("HTTP client: {e}"));
    with_proxy(base_builder()?, proxy).build().map_err(|e| fail(e.to_string()))
}

/// A client built for these proxy settings.
struct Cached {
    settings: Arc<ProxySettings>,
    client: reqwest::Client,
}

fn cached_client(slot: &Mutex<Option<Cached>>, build: impl Fn(&ProxySettings) -> IdeResult<reqwest::Client>) -> IdeResult<reqwest::Client> {
    let proxy = ide_core::proxy_settings::proxy();
    let mut cached = slot.lock();
    if let Some(c) = cached.as_ref()
        && *c.settings == *proxy
    {
        return Ok(c.client.clone());
    }
    let client = build(&proxy)?;
    *cached = Some(Cached { settings: proxy, client: client.clone() });
    Ok(client)
}

/// The client for the current proxy settings, rebuilt when they change.
pub fn shared() -> IdeResult<reqwest::Client> {
    static CLIENT: Mutex<Option<Cached>> = Mutex::new(None);
    cached_client(&CLIENT, build)
}

/// An error with its causes ("error sending request: … connection refused"), so
/// messages surfaced to the user keep the step that actually failed.
pub fn describe(e: &(dyn std::error::Error + 'static)) -> String {
    let mut msg = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        let s_msg = s.to_string();
        if !msg.contains(&s_msg) {
            msg.push_str(": ");
            msg.push_str(&s_msg);
        }
        source = s.source();
    }
    msg
}
