//! OAuth sign-in for Streamable HTTP MCP servers: authorization-server
//! discovery, PKCE with a loopback redirect, keyring persistence, serialized
//! refresh and local sign-out. rmcp drives the protocol; Blade owns every
//! network request, the redirect listener and storage.
//!
//! Tokens are bound to the MCP server URL they were issued for and to the
//! authorization server metadata found at sign-in, so a changed URL never
//! receives them and refreshes always go to the issuing server.
use super::{config::OAuthSettings, credentials::SecretStore, RuntimeError};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use futures_util::StreamExt;
use rmcp::transport::{
    auth::{AuthorizationMetadata, AuthorizationMetadataSource},
    AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession,
    CredentialRefreshGuard, CredentialStore, OAuthHttpClient, OAuthHttpClientFuture,
    OAuthHttpRequest, StoredCredentials,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, LazyLock, Mutex, RwLock},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{mpsc, Semaphore},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BODY_BYTES: usize = 1024 * 1024;
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CALLBACK_READ_TIMEOUT: Duration = Duration::from_secs(5);
const CALLBACK_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REQUEST_LINE_BYTES: usize = 8 * 1024;
const MAX_CALLBACK_HEAD_BYTES: usize = 64 * 1024;
const MAX_CONCURRENT_CALLBACK_CONNS: usize = 8;
/// Windows Credential Manager holds at most 2560 bytes per entry (UTF-16), so
/// stored state is base64 split across entries well below that.
const CHUNK_CHARS: usize = 1000;
const MAX_CHUNKS: usize = 48;
const MANIFEST: &str = "oauth";
const MAX_READ_RETRIES: usize = 3;

/// Everything persisted for one integration.
#[derive(Serialize, Deserialize)]
struct Persisted {
    /// The MCP server URL the tokens were issued for.
    resource: String,
    metadata: AuthorizationMetadata,
    credentials: StoredCredentials,
}

fn map(error: AuthError) -> RuntimeError {
    match error {
        AuthError::AuthorizationRequired | AuthError::TokenRefreshRejected(_) => {
            RuntimeError::AuthenticationRequired
        }
        AuthError::NoAuthorizationSupport
        | AuthError::MetadataError(_)
        | AuthError::PkceUnsupported => RuntimeError::OAuthUnsupported,
        AuthError::CredentialStoreError(_) => RuntimeError::SecretUnavailable,
        AuthError::HttpError(_) | AuthError::TokenRefreshFailed(_) => {
            RuntimeError::ServerUnreachable
        }
        _ => RuntimeError::AuthorizationFailed,
    }
}

/// Returns `true` when `ip` is a loopback, link-local, unspecified, multicast,
/// private (RFC 1918 / ULA), CGNAT, or documentation address that a remote
/// OAuth endpoint must never reach.
pub(super) fn is_disallowed_remote_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_cgnat = octets[0] == 100 && (octets[1] & 0xc0) == 64;
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || is_cgnat
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
        }
    }
}

/// Validates whether an OAuth endpoint URL is permitted given whether the
/// owning MCP server itself is a loopback endpoint.
///
/// Remote `https://` MCP servers must NEVER redirect OAuth registration,
/// authorization, or token requests to `http://`, loopback, or private/link-local
/// IP addresses.
fn endpoint_allowed(url: &reqwest::Url, allow_loopback: bool) -> bool {
    if allow_loopback {
        return url.scheme() == "https" || (url.scheme() == "http" && super::http::loopback(url));
    }
    if url.scheme() != "https" || super::http::loopback(url) {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_disallowed_remote_ip(ip) {
            return false;
        }
    }
    true
}

/// HTTPS, or plain HTTP to this machine only (for the MCP server URL itself).
fn protected(url: &reqwest::Url) -> bool {
    endpoint_allowed(url, true)
}

/// Custom DNS resolver for remote OAuth clients that rejects DNS rebinding to
/// loopback, link-local (including cloud metadata 169.254.169.254), private,
/// multicast, or unspecified addresses.
struct SafeOAuthDnsResolver;

impl reqwest::dns::Resolve for SafeOAuthDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await
                .map_err(|err| Box::new(err) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            if addrs.is_empty() {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::NotFound,
                    "OAuth host resolved to no addresses",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            if addrs.iter().any(|addr| is_disallowed_remote_ip(addr.ip())) {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "OAuth host resolved to a disallowed local or private address",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

/// Extract the `Bearer` challenge from potentially multiple `WWW-Authenticate`
/// headers, falling back to joining all values if none explicitly names Bearer.
pub(super) fn extract_bearer_challenge(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let mut all = Vec::new();
    for value in headers.get_all(reqwest::header::WWW_AUTHENTICATE) {
        let Ok(text) = value.to_str() else {
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower == "bearer"
            || lower.starts_with("bearer ")
            || lower.starts_with("bearer\t")
            || lower.contains(", bearer ")
            || lower.contains(",bearer ")
            || lower.contains(", bearer\t")
        {
            return Some(trimmed.to_owned());
        }
        all.push(trimmed.to_owned());
    }
    (!all.is_empty()).then(|| all.join(", "))
}

fn validate_metadata_endpoints(
    metadata: &AuthorizationMetadata,
    allow_loopback: bool,
) -> Result<(), RuntimeError> {
    for endpoint in [&metadata.authorization_endpoint, &metadata.token_endpoint] {
        if !reqwest::Url::parse(endpoint)
            .is_ok_and(|parsed| endpoint_allowed(&parsed, allow_loopback))
        {
            return Err(RuntimeError::OAuthUnsupported);
        }
    }
    if let Some(registration) = metadata.registration_endpoint.as_deref() {
        if !reqwest::Url::parse(registration)
            .is_ok_and(|parsed| endpoint_allowed(&parsed, allow_loopback))
        {
            return Err(RuntimeError::OAuthUnsupported);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Network

/// Every OAuth request rmcp makes goes through here. Redirects are never
/// followed, including for client registration: a redirected POST would carry
/// its body to a destination nobody approved.
struct BladeOAuthHttp {
    client: reqwest::Client,
    allow_loopback: bool,
}

impl BladeOAuthHttp {
    fn new(allow_loopback: bool) -> Result<Self, RuntimeError> {
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(HTTP_TIMEOUT)
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(0)
            .user_agent(concat!("ZaguanBlade/", env!("CARGO_PKG_VERSION")));
        if !allow_loopback {
            builder = builder.dns_resolver(Arc::new(SafeOAuthDnsResolver));
        }
        Ok(Self {
            client: builder.build().map_err(|_| RuntimeError::LaunchFailed)?,
            allow_loopback,
        })
    }

    /// The server's `WWW-Authenticate` challenge, which may name its protected
    /// resource metadata. Falls back to a minimal unauthenticated `POST` probe
    /// when a POST-only Streamable HTTP MCP server answers `GET` with 405.
    async fn challenge(
        &self,
        url: &str,
        extra_headers: &[(reqwest::header::HeaderName, reqwest::header::HeaderValue)],
    ) -> Option<String> {
        let mut get_req = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT, "text/event-stream");
        for (name, value) in extra_headers {
            get_req = get_req.header(name, value);
        }
        let response = get_req.send().await.ok()?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return extract_bearer_challenge(response.headers());
        }
        if response.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED {
            let mut post_req = self
                .client
                .post(url)
                .header(
                    reqwest::header::ACCEPT,
                    "text/event-stream, application/json",
                )
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(
                    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"ZaguanBlade","version":"1"}}}"#,
                );
            for (name, value) in extra_headers {
                post_req = post_req.header(name, value);
            }
            let post_response = post_req.send().await.ok()?;
            if post_response.status() == reqwest::StatusCode::UNAUTHORIZED {
                return extract_bearer_challenge(post_response.headers());
            }
        }
        None
    }
}

impl OAuthHttpClient for BladeOAuthHttp {
    fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
        Box::pin(async move {
            let request = reqwest::Request::try_from(request.request)?;
            if !endpoint_allowed(request.url(), self.allow_loopback) {
                return Err("OAuth endpoint violates transport/host policy".into());
            }
            let response = self.client.execute(request).await?;
            let mut builder = oauth2::http::Response::builder()
                .status(response.status())
                .version(response.version());
            for (name, value) in response.headers() {
                builder = builder.header(name, value);
            }
            let mut body = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                if chunk.len() > MAX_BODY_BYTES - body.len() {
                    return Err("OAuth response body too large".into());
                }
                body.extend_from_slice(&chunk);
            }
            Ok(builder.body(body)?)
        })
    }
}

// ---------------------------------------------------------------------------
// Storage

/// Per-integration synchronization protecting manifest + chunk reads, writes,
/// and erasures from interleaving with concurrent refreshes or sign-out.
static STORAGE_LOCKS: LazyLock<Mutex<HashMap<Uuid, Arc<RwLock<()>>>>> =
    LazyLock::new(Default::default);

fn storage_lock(integration: Uuid) -> Arc<RwLock<()>> {
    STORAGE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(integration)
        .or_default()
        .clone()
}

fn read(secrets: &dyn SecretStore, integration: Uuid) -> Result<Option<Persisted>, RuntimeError> {
    let lock = storage_lock(integration);
    let _guard = lock
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    read_unlocked(secrets, integration)
}

fn read_unlocked(
    secrets: &dyn SecretStore,
    integration: Uuid,
) -> Result<Option<Persisted>, RuntimeError> {
    for attempt in 0..MAX_READ_RETRIES {
        let Some((generation, count)) = manifest(secrets, integration)? else {
            return Ok(None);
        };
        let mut encoded = String::new();
        let mut missing_chunk = false;
        for index in 0..count {
            let Some(chunk) =
                secrets.get_internal(integration, &format!("{MANIFEST}.{generation}.{index}"))?
            else {
                missing_chunk = true;
                break;
            };
            encoded.push_str(&chunk);
        }
        if missing_chunk {
            // If another process/writer advanced the manifest generation while we
            // were reading chunks, retry against the new generation before concluding
            // the state is torn/signed out.
            if attempt + 1 < MAX_READ_RETRIES {
                if let Some((latest_gen, _)) = manifest(secrets, integration)? {
                    if latest_gen != generation {
                        continue;
                    }
                }
            }
            return Ok(None);
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| RuntimeError::SecretUnavailable)?;
        return serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| RuntimeError::SecretUnavailable);
    }
    Ok(None)
}

fn manifest(
    secrets: &dyn SecretStore,
    integration: Uuid,
) -> Result<Option<(String, usize)>, RuntimeError> {
    let Some(manifest) = secrets.get_internal(integration, MANIFEST)? else {
        return Ok(None);
    };
    let mut parts = manifest.split(' ');
    match (
        parts.next(),
        parts.next(),
        parts.next().and_then(|count| count.parse().ok()),
        parts.next(),
    ) {
        (Some("v1"), Some(generation), Some(count), None)
            if count <= MAX_CHUNKS
                && generation.len() == 8
                && generation.bytes().all(|c| c.is_ascii_hexdigit()) =>
        {
            Ok(Some((generation.to_owned(), count)))
        }
        _ => Err(RuntimeError::SecretUnavailable),
    }
}

/// New chunks are written under a fresh generation before the manifest
/// switches to them, so a failed write never leaves a mixed credential.
#[cfg(test)]
fn write(
    secrets: &dyn SecretStore,
    integration: Uuid,
    persisted: &Persisted,
) -> Result<(), RuntimeError> {
    write_with_cancel(secrets, integration, persisted, None)
}

fn write_with_cancel(
    secrets: &dyn SecretStore,
    integration: Uuid,
    persisted: &Persisted,
    cancel: Option<&CancellationToken>,
) -> Result<(), RuntimeError> {
    let lock = storage_lock(integration);
    let _guard = lock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(RuntimeError::Cancelled);
    }
    let encoded = URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(persisted).map_err(|_| RuntimeError::SecretUnavailable)?);
    let chunks: Vec<_> = encoded.as_bytes().chunks(CHUNK_CHARS).collect();
    if chunks.len() > MAX_CHUNKS {
        return Err(RuntimeError::InvalidSecret);
    }
    let previous = manifest(secrets, integration).ok().flatten();
    let generation = Uuid::new_v4().simple().to_string()[..8].to_owned();
    for (index, chunk) in chunks.iter().enumerate() {
        // Base64 is ASCII, so every chunk is valid UTF-8.
        let chunk = std::str::from_utf8(chunk).map_err(|_| RuntimeError::SecretUnavailable)?;
        secrets.set_internal(
            integration,
            &format!("{MANIFEST}.{generation}.{index}"),
            chunk,
        )?;
    }
    secrets.set_internal(
        integration,
        MANIFEST,
        &format!("v1 {generation} {}", chunks.len()),
    )?;
    if let Some((old, count)) = previous {
        for index in 0..count {
            let _ = secrets.delete_internal(integration, &format!("{MANIFEST}.{old}.{index}"));
        }
    }
    Ok(())
}

fn erase(secrets: &dyn SecretStore, integration: Uuid) -> Result<(), RuntimeError> {
    let lock = storage_lock(integration);
    let _guard = lock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous = manifest(secrets, integration).ok().flatten();
    secrets.delete_internal(integration, MANIFEST)?;
    if let Some((generation, count)) = previous {
        for index in 0..count {
            let _ =
                secrets.delete_internal(integration, &format!("{MANIFEST}.{generation}.{index}"));
        }
    }
    Ok(())
}

/// One refresh at a time per integration, across every connection to it.
static REFRESHING: LazyLock<Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);

fn refresh_lock(integration: Uuid) -> Arc<tokio::sync::Mutex<()>> {
    REFRESHING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(integration)
        .or_default()
        .clone()
}

/// rmcp's view of the keyring for one integration and server URL.
struct KeyringCredentials {
    integration: Uuid,
    resource: String,
    metadata: AuthorizationMetadata,
    secrets: Arc<dyn SecretStore>,
    cancel: Option<CancellationToken>,
}

impl KeyringCredentials {
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn SecretStore, Uuid) -> Result<T, RuntimeError> + Send + 'static,
    ) -> Result<T, AuthError> {
        let secrets = self.secrets.clone();
        let integration = self.integration;
        tokio::task::spawn_blocking(move || work(secrets.as_ref(), integration))
            .await
            .map_err(|_| AuthError::CredentialStoreError("unavailable".into()))?
            .map_err(|_| AuthError::CredentialStoreError("unavailable".into()))
    }
}

#[async_trait::async_trait]
impl CredentialStore for KeyringCredentials {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let resource = self.resource.clone();
        self.blocking(move |secrets, integration| {
            Ok(read(secrets, integration)?
                .filter(|persisted| persisted.resource == resource)
                .map(|persisted| persisted.credentials))
        })
        .await
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let persisted = Persisted {
            resource: self.resource.clone(),
            metadata: self.metadata.clone(),
            credentials,
        };
        let cancel = self.cancel.clone();
        self.blocking(move |secrets, integration| {
            write_with_cancel(secrets, integration, &persisted, cancel.as_ref())
        })
        .await
    }

    async fn clear(&self) -> Result<(), AuthError> {
        self.blocking(erase).await
    }

    /// A revoked refresh token means signing in again; don't keep it around.
    async fn on_refresh_token_rejected(&self, _: &StoredCredentials) -> Result<(), AuthError> {
        self.blocking(erase).await
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        Ok(Some(CredentialRefreshGuard::new(
            refresh_lock(self.integration).lock_owned().await,
        )))
    }
}

/// Whether stored tokens exist for this server URL. Never reads them into the UI.
pub fn signed_in(
    secrets: &dyn SecretStore,
    integration: Uuid,
    url: &str,
) -> Result<bool, RuntimeError> {
    Ok(read(secrets, integration)?.is_some_and(|persisted| {
        persisted.resource == url && persisted.credentials.token_response.is_some()
    }))
}

/// Local sign-out. Serialized with refreshes so one in flight cannot save the
/// tokens back afterwards. The authorization server is not contacted.
pub async fn sign_out(
    secrets: Arc<dyn SecretStore>,
    integration: Uuid,
) -> Result<(), RuntimeError> {
    let _guard = refresh_lock(integration).lock_owned().await;
    tokio::task::spawn_blocking(move || erase(secrets.as_ref(), integration))
        .await
        .map_err(|_| RuntimeError::SecretUnavailable)?
}

/// A manager for a connection, from stored state only: no browser, no prompt.
pub(super) async fn manager(
    secrets: Arc<dyn SecretStore>,
    integration: Uuid,
    url: &str,
) -> Result<AuthorizationManager, RuntimeError> {
    let parsed = reqwest::Url::parse(url).map_err(|_| RuntimeError::UnsupportedTransport)?;
    let allow_loopback = super::http::loopback(&parsed);
    let read_secrets = secrets.clone();
    let persisted = tokio::task::spawn_blocking(move || read(read_secrets.as_ref(), integration))
        .await
        .map_err(|_| RuntimeError::SecretUnavailable)??
        .filter(|persisted| persisted.resource == url)
        .ok_or(RuntimeError::AuthenticationRequired)?;
    validate_metadata_endpoints(&persisted.metadata, allow_loopback)?;
    let mut manager = AuthorizationManager::new_with_oauth_http_client(
        url,
        Arc::new(BladeOAuthHttp::new(allow_loopback)?),
    )
    .await
    .map_err(map)?;
    manager.set_metadata(persisted.metadata.clone());
    manager.set_credential_store(KeyringCredentials {
        integration,
        resource: url.to_owned(),
        metadata: persisted.metadata,
        secrets,
        cancel: None,
    });
    if !manager.initialize_from_store().await.map_err(map)? {
        return Err(RuntimeError::AuthenticationRequired);
    }
    Ok(manager)
}

// ---------------------------------------------------------------------------
// Sign-in

/// Text for the page the browser shows after the redirect, already translated.
pub struct CallbackPage {
    pub success: String,
    pub failure: String,
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn page(status: &str, message: &str) -> String {
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Zaguán Blade</title>\
         <body style=\"font-family:system-ui,sans-serif;margin:3rem\"><p>{}</p></body>",
        escape(message)
    );
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\n\
         Referrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// What arrived at the redirect URI.
enum Callback {
    /// The full callback URL, for rmcp to validate state, issuer and code.
    Code(String),
    Denied,
    Failed,
}

async fn write_response(stream: &mut tokio::net::TcpStream, response: &str) {
    let _ = tokio::time::timeout(CALLBACK_WRITE_TIMEOUT, async {
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
    })
    .await;
}

/// Normalize an HTTP request-target into an origin-form path+query starting with `/`.
/// Accepts origin-form (`/callback?...`) and matching loopback absolute-form
/// (`http://127.0.0.1:<port>/callback?...`).
fn normalize_callback_target(target: &str, port: u16) -> Option<String> {
    if target.starts_with('/') {
        return Some(target.to_owned());
    }
    let parsed = reqwest::Url::parse(target).ok()?;
    if parsed.scheme() != "http"
        || !super::http::loopback(&parsed)
        || parsed.port_or_known_default() != Some(port)
    {
        return None;
    }
    let mut normalized = parsed.path().to_owned();
    if let Some(query) = parsed.query() {
        normalized.push('?');
        normalized.push_str(query);
    }
    normalized.starts_with('/').then_some(normalized)
}

/// The request target of one bounded HTTP request head, or None.
///
/// Only the first request line (bounded to `MAX_REQUEST_LINE_BYTES`) is UTF-8
/// validated; remaining headers (including large or non-UTF-8 localhost dev
/// cookies up to `MAX_CALLBACK_HEAD_BYTES`) are drained without failing.
async fn request_target(stream: &mut tokio::net::TcpStream, port: u16) -> Option<String> {
    let mut head = Vec::new();
    let mut buffer = [0u8; 2048];
    let mut request_line_end: Option<usize> = None;

    let read = async {
        loop {
            if let Some(end) = request_line_end {
                if head.windows(4).any(|window| window == b"\r\n\r\n")
                    || head.len() >= MAX_CALLBACK_HEAD_BYTES
                {
                    return Some(end);
                }
            } else if let Some(crlf) = head.windows(2).position(|window| window == b"\r\n") {
                if crlf > MAX_REQUEST_LINE_BYTES {
                    return None;
                }
                request_line_end = Some(crlf);
                if head.windows(4).any(|window| window == b"\r\n\r\n") {
                    return Some(crlf);
                }
            } else if head.len() > MAX_REQUEST_LINE_BYTES {
                return None;
            }

            let count = stream.read(&mut buffer).await.ok()?;
            if count == 0 {
                return request_line_end;
            }
            let remaining = MAX_CALLBACK_HEAD_BYTES.saturating_sub(head.len());
            let take = count.min(remaining);
            head.extend_from_slice(&buffer[..take]);
            if request_line_end.is_none() {
                if let Some(crlf) = head.windows(2).position(|window| window == b"\r\n") {
                    if crlf > MAX_REQUEST_LINE_BYTES {
                        return None;
                    }
                    request_line_end = Some(crlf);
                } else if head.len() > MAX_REQUEST_LINE_BYTES {
                    return None;
                }
            }
            if take < count {
                // Header block exceeded MAX_CALLBACK_HEAD_BYTES, but if we already
                // captured a valid request line we can proceed safely.
                return request_line_end;
            }
        }
    };
    let line_end = tokio::time::timeout(CALLBACK_READ_TIMEOUT, read)
        .await
        .ok()??;
    let line = std::str::from_utf8(&head[..line_end]).ok()?;
    let mut parts = line.split(' ');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("GET"), Some(target), Some(version), None) if version.starts_with("HTTP/1.") => {
            normalize_callback_target(target, port)
        }
        _ => None,
    }
}

/// Waits for the browser to return with this sign-in's `state`. Connections are
/// handled concurrently (capped by a semaphore) so idle/speculative browser
/// sockets cannot stall the real OAuth redirect.
async fn await_callback(
    listener: &TcpListener,
    port: u16,
    state: &str,
    texts: &CallbackPage,
) -> Result<(Callback, tokio::net::TcpStream), RuntimeError> {
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CALLBACK_CONNS));
    let (matched_tx, mut matched_rx) = mpsc::channel::<(Callback, tokio::net::TcpStream)>(1);
    let mut tasks = JoinSet::new();
    let expected_state = Arc::new(state.to_owned());
    let failure_page = Arc::new(texts.failure.clone());

    loop {
        tokio::select! {
            biased;
            matched = matched_rx.recv() => {
                tasks.abort_all();
                return matched.ok_or(RuntimeError::AuthorizationFailed);
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            permit_res = semaphore.clone().acquire_owned() => {
                let Ok(permit) = permit_res else {
                    return Err(RuntimeError::AuthorizationFailed);
                };
                let (mut stream, _) = tokio::select! {
                    biased;
                    matched = matched_rx.recv() => {
                        tasks.abort_all();
                        return matched.ok_or(RuntimeError::AuthorizationFailed);
                    }
                    accepted = listener.accept() => {
                        accepted.map_err(|_| RuntimeError::AuthorizationFailed)?
                    }
                };
                let matched_tx = matched_tx.clone();
                let expected_state = expected_state.clone();
                let failure_page = failure_page.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    let Some(target) = request_target(&mut stream, port).await else {
                        write_response(&mut stream, &page("400 Bad Request", &failure_page)).await;
                        return;
                    };
                    let url = format!("http://127.0.0.1:{port}{target}");
                    let Ok(parsed) = reqwest::Url::parse(&url) else {
                        write_response(&mut stream, &page("400 Bad Request", &failure_page)).await;
                        return;
                    };
                    let query: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
                    if parsed.path() != "/callback"
                        || query.get("state").map(String::as_str) != Some(expected_state.as_str())
                    {
                        write_response(&mut stream, &page("404 Not Found", &failure_page)).await;
                        return;
                    }
                    let callback = match query.get("error").map(String::as_str) {
                        Some("access_denied") => Callback::Denied,
                        Some(_) => Callback::Failed,
                        None => Callback::Code(url),
                    };
                    if let Err(mpsc::error::SendError((_, mut unused_stream))) =
                        matched_tx.send((callback, stream)).await
                    {
                        write_response(&mut unused_stream, &page("404 Not Found", &failure_page))
                            .await;
                    }
                });
            }
        }
    }
}

/// Interactive sign-in. `open` shows the authorization page in the user's
/// browser. Existing tokens are replaced only when the new sign-in succeeds.
pub async fn sign_in(
    url: &str,
    settings: &OAuthSettings,
    extra_headers: &[(reqwest::header::HeaderName, reqwest::header::HeaderValue)],
    integration: Uuid,
    secrets: Arc<dyn SecretStore>,
    open: impl FnOnce(&str) -> Result<(), RuntimeError>,
    texts: &CallbackPage,
    cancel: &CancellationToken,
) -> Result<(), RuntimeError> {
    let work = async {
        let parsed = reqwest::Url::parse(url).map_err(|_| RuntimeError::UnsupportedTransport)?;
        if !protected(&parsed) {
            return Err(RuntimeError::OAuthUnsupported);
        }
        let allow_loopback = super::http::loopback(&parsed);
        let http = BladeOAuthHttp::new(allow_loopback)?;
        let challenge = http.challenge(url, extra_headers).await;
        let mut manager = AuthorizationManager::new_with_oauth_http_client(url, Arc::new(http))
            .await
            .map_err(map)?;
        let resolution = manager
            .resolve_metadata_from_challenge(challenge.as_deref())
            .await
            .map_err(map)?;
        // Guessed endpoints on the MCP host are not a published authorization server.
        if resolution.source == AuthorizationMetadataSource::LegacyEndpointFallback {
            return Err(RuntimeError::OAuthUnsupported);
        }
        let metadata = resolution.metadata;
        validate_metadata_endpoints(&metadata, allow_loopback)?;
        manager.set_metadata(metadata.clone());
        manager.set_credential_store(KeyringCredentials {
            integration,
            resource: url.to_owned(),
            metadata,
            secrets,
            cancel: Some(cancel.clone()),
        });

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|_| RuntimeError::AuthorizationFailed)?;
        let port = listener
            .local_addr()
            .map_err(|_| RuntimeError::AuthorizationFailed)?
            .port();
        let mut request = AuthorizationRequest::new(format!("http://127.0.0.1:{port}/callback"))
            .with_client_name("Zaguán Blade");
        if !settings.scopes.is_empty() {
            request = request.with_scopes(settings.scopes.iter().cloned());
        }
        if let Some(client_id) = &settings.client_id {
            request = request.with_preregistered_client(client_id.clone());
        }
        let session = AuthorizationSession::new(manager, request)
            .await
            .map_err(|(_, error)| map(error))?;
        let authorization = reqwest::Url::parse(session.get_authorization_url())
            .ok()
            .filter(|endpoint| endpoint_allowed(endpoint, allow_loopback))
            .ok_or(RuntimeError::OAuthUnsupported)?;
        let state = authorization
            .query_pairs()
            .find(|(key, _)| key == "state")
            .map(|(_, value)| value.into_owned())
            .ok_or(RuntimeError::AuthorizationFailed)?;
        open(authorization.as_str())?;

        let (callback, mut stream) = await_callback(&listener, port, &state, texts).await?;
        let result = match callback {
            Callback::Code(callback) => session
                .handle_callback_url(&callback)
                .await
                .map(|_| ())
                .map_err(map),
            Callback::Denied => Err(RuntimeError::AuthorizationDenied),
            Callback::Failed => Err(RuntimeError::AuthorizationFailed),
        };
        let response = match result {
            Ok(()) => page("200 OK", &texts.success),
            Err(_) => page("400 Bad Request", &texts.failure),
        };
        write_response(&mut stream, &response).await;
        result
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(RuntimeError::Cancelled),
        result = tokio::time::timeout(SIGN_IN_TIMEOUT, work) => result.unwrap_or(Err(RuntimeError::TimedOut)),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use oauth2::TokenResponse;
    use rmcp::transport::auth::OAuthTokenResponse;

    #[derive(Default)]
    pub(crate) struct MemorySecrets(pub Mutex<HashMap<(Uuid, String), String>>);
    impl SecretStore for MemorySecrets {
        fn get(&self, _: Uuid, _: &str) -> Result<Option<String>, RuntimeError> {
            Ok(None)
        }
        fn get_internal(
            &self,
            integration: Uuid,
            key: &str,
        ) -> Result<Option<String>, RuntimeError> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(&(integration, key.to_owned()))
                .cloned())
        }
        fn set_internal(
            &self,
            integration: Uuid,
            key: &str,
            value: &str,
        ) -> Result<(), RuntimeError> {
            // Mirrors the Windows per-entry bound.
            assert!(value.len() * 2 <= 2560);
            self.0
                .lock()
                .unwrap()
                .insert((integration, key.to_owned()), value.to_owned());
            Ok(())
        }
        fn delete_internal(&self, integration: Uuid, key: &str) -> Result<(), RuntimeError> {
            self.0
                .lock()
                .unwrap()
                .remove(&(integration, key.to_owned()));
            Ok(())
        }
    }

    fn persisted(resource: &str, token: &str) -> Persisted {
        let token: OAuthTokenResponse = serde_json::from_value(
            serde_json::json!({"access_token": token, "token_type": "bearer"}),
        )
        .unwrap();
        let mut metadata = AuthorizationMetadata::default();
        metadata.authorization_endpoint = "https://auth.example.com/authorize".into();
        metadata.token_endpoint = "https://auth.example.com/token".into();
        metadata.issuer = Some("https://auth.example.com".into());
        Persisted {
            resource: resource.into(),
            metadata,
            // No expiry, so a connection uses the token without refreshing.
            credentials: StoredCredentials::new("client".into(), Some(token), vec![], None),
        }
    }

    pub(crate) fn store(secrets: &dyn SecretStore, integration: Uuid, resource: &str, token: &str) {
        write(secrets, integration, &persisted(resource, token)).unwrap();
    }

    #[test]
    fn large_state_is_chunked_and_replaced_atomically() {
        let secrets = MemorySecrets::default();
        let id = Uuid::new_v4();
        assert!(!signed_in(&secrets, id, "https://mcp.example.com").unwrap());
        // A JWT-sized token needs several entries.
        store(&secrets, id, "https://mcp.example.com", &"j".repeat(6000));
        let first = secrets.0.lock().unwrap().len();
        assert!(first > 4);
        assert!(signed_in(&secrets, id, "https://mcp.example.com").unwrap());
        // Tokens never follow a changed server URL.
        assert!(!signed_in(&secrets, id, "https://other.example.com").unwrap());
        store(&secrets, id, "https://mcp.example.com", "short");
        // The previous generation's chunks are gone.
        assert_eq!(secrets.0.lock().unwrap().len(), 2);
        let read = read(&secrets, id).unwrap().unwrap();
        assert_eq!(
            read.credentials
                .token_response
                .unwrap()
                .access_token()
                .secret(),
            "short"
        );
        erase(&secrets, id).unwrap();
        assert!(secrets.0.lock().unwrap().is_empty());
        assert!(write(
            &secrets,
            id,
            &persisted("https://mcp.example.com", &"x".repeat(60_000))
        )
        .is_err());
    }

    #[test]
    fn torn_or_foreign_state_reads_as_signed_out() {
        let secrets = MemorySecrets::default();
        let id = Uuid::new_v4();
        store(&secrets, id, "https://mcp.example.com", &"j".repeat(3000));
        let chunk = secrets
            .0
            .lock()
            .unwrap()
            .keys()
            .find(|(_, key)| key.ends_with(".1"))
            .cloned()
            .unwrap();
        secrets.0.lock().unwrap().remove(&chunk);
        assert!(!signed_in(&secrets, id, "https://mcp.example.com").unwrap());
        secrets.set_internal(id, MANIFEST, "v2 nonsense").unwrap();
        assert_eq!(
            signed_in(&secrets, id, "https://mcp.example.com"),
            Err(RuntimeError::SecretUnavailable)
        );
    }

    /// A locked keyring is an error the user can act on, never "signed out":
    /// that would offer a fresh sign-in and overwrite working tokens.
    #[tokio::test]
    async fn a_locked_keyring_is_not_mistaken_for_signed_out() {
        struct Locked;
        impl SecretStore for Locked {
            fn get(&self, _: Uuid, _: &str) -> Result<Option<String>, RuntimeError> {
                Err(RuntimeError::SecretUnavailable)
            }
        }
        let id = Uuid::new_v4();
        let url = "https://mcp.example.com";
        assert_eq!(
            signed_in(&Locked, id, url),
            Err(RuntimeError::SecretUnavailable)
        );
        assert_eq!(
            write(&Locked, id, &persisted(url, "token")),
            Err(RuntimeError::SecretUnavailable)
        );
        let locked: Arc<dyn SecretStore> = Arc::new(Locked);
        assert_eq!(
            sign_out(locked.clone(), id).await,
            Err(RuntimeError::SecretUnavailable)
        );
        assert!(matches!(
            manager(locked, id, url).await,
            Err(RuntimeError::SecretUnavailable)
        ));
    }

    #[test]
    fn callback_pages_escape_server_independent_text() {
        let response = page("200 OK", "<script>alert(1)</script> & done");
        assert!(response.contains("&lt;script&gt;"));
        assert!(response.contains("default-src 'none'"));
        assert!(!response.contains("<script>"));
    }

    #[tokio::test]
    async fn callback_listener_ignores_requests_without_this_sign_in_state() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let texts = CallbackPage {
            success: "ok".into(),
            failure: "no".into(),
        };
        let client = async {
            for target in [
                "/callback?code=x&state=forged",
                "/other?state=s1",
                "/callback?code=c&state=s1",
            ] {
                let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .unwrap();
                stream
                    .write_all(format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                    .await
                    .unwrap();
                if target.ends_with("s1") && target.starts_with("/callback") {
                    break;
                }
                let mut response = String::new();
                stream.read_to_string(&mut response).await.unwrap();
                assert!(response.starts_with("HTTP/1.1 404"));
            }
        };
        let (result, _) = tokio::join!(await_callback(&listener, port, "s1", &texts), client);
        let (Callback::Code(url), _) = result.unwrap() else {
            panic!()
        };
        assert_eq!(
            url,
            format!("http://127.0.0.1:{port}/callback?code=c&state=s1")
        );
    }

    #[test]
    fn oauth_destinations_must_be_protected() {
        let url = |value: &str| reqwest::Url::parse(value).unwrap();
        assert!(protected(&url("https://auth.example.com/token")));
        assert!(protected(&url("http://127.0.0.1:9000/token")));
        assert!(!protected(&url("http://auth.example.com/token")));
        assert!(!protected(&url("ftp://auth.example.com/token")));

        // Remote MCP servers must reject http://, loopback, and private/metadata IPs.
        assert!(endpoint_allowed(&url("https://auth.example.com/token"), false));
        assert!(!endpoint_allowed(&url("http://127.0.0.1:9000/register"), false));
        assert!(!endpoint_allowed(&url("https://127.0.0.1:9000/token"), false));
        assert!(!endpoint_allowed(&url("https://localhost:9000/authorize"), false));
        assert!(!endpoint_allowed(&url("https://169.254.169.254/latest"), false));
        assert!(!endpoint_allowed(&url("https://10.0.0.1/token"), false));
        assert!(endpoint_allowed(&url("http://127.0.0.1:9000/token"), true));

        assert!(is_disallowed_remote_ip("127.0.0.1".parse().unwrap()));
        assert!(is_disallowed_remote_ip("169.254.169.254".parse().unwrap()));
        assert!(is_disallowed_remote_ip("192.168.1.5".parse().unwrap()));
        assert!(is_disallowed_remote_ip("100.64.0.1".parse().unwrap()));
        assert!(is_disallowed_remote_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_disallowed_remote_ip("93.184.216.34".parse().unwrap()));
    }

    #[test]
    fn extract_bearer_challenge_finds_bearer_among_multiple_headers() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.append(
            reqwest::header::WWW_AUTHENTICATE,
            reqwest::header::HeaderValue::from_static("Basic realm=\"proxy\""),
        );
        headers.append(
            reqwest::header::WWW_AUTHENTICATE,
            reqwest::header::HeaderValue::from_static(
                "Bearer resource_metadata=\"https://mcp.example.com/.well-known/oauth-protected-resource\", scope=\"read\"",
            ),
        );
        let challenge = extract_bearer_challenge(&headers).unwrap();
        assert!(challenge.starts_with("Bearer resource_metadata="));
    }

    #[tokio::test]
    async fn callback_listener_tolerates_large_non_utf8_cookies_and_idle_probes() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let texts = CallbackPage {
            success: "ok".into(),
            failure: "no".into(),
        };

        // Hold open an idle speculative socket while the real redirect arrives with >10 KiB
        // of cookies containing raw non-UTF-8 bytes.
        let _idle_socket = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();

        let client = async {
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let mut raw = format!(
                "GET http://127.0.0.1:{port}/callback?code=c2&state=s2 HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: dev="
            )
            .into_bytes();
            raw.extend(std::iter::repeat_n(b'a', 10 * 1024));
            raw.extend_from_slice(&[0xff, 0xfe, b'\r', b'\n', b'\r', b'\n']);
            stream.write_all(&raw).await.unwrap();
        };

        let (result, _) = tokio::join!(await_callback(&listener, port, "s2", &texts), client);
        let (Callback::Code(url), _) = result.unwrap() else {
            panic!("expected callback code")
        };
        assert_eq!(
            url,
            format!("http://127.0.0.1:{port}/callback?code=c2&state=s2")
        );
    }

    #[tokio::test]
    async fn challenge_falls_back_to_post_on_405() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.starts_with("GET ") {
                    "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"\r\nWWW-Authenticate: Bearer scope=\"tools:read\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                };
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let http = BladeOAuthHttp::new(true).unwrap();
        let challenge = http
            .challenge(&format!("http://{addr}/mcp"), &[])
            .await
            .expect("expected POST 401 challenge");
        assert_eq!(challenge, "Bearer scope=\"tools:read\"");
        server.await.unwrap();
    }
}
