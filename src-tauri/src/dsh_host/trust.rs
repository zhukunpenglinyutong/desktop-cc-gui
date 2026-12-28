use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, LazyLock, Mutex,
};
use std::time::Duration;
use tokio::time::sleep;

use super::{
    lock,
    rpc::{origin_is_local, DESCRIBE_CONNECT_TIMEOUT, DESCRIBE_TOTAL_TIMEOUT},
};

/// Launch-token exchange retries while the host finishes binding its
/// listener: the token line can land before the HTTP server answers.
const TOKEN_EXCHANGE_ATTEMPTS: usize = 6;
const TOKEN_EXCHANGE_RETRY_INTERVAL: Duration = Duration::from_millis(400);
/// Readiness-loop cadence for re-exchanging a stored token while probes
/// keep coming back 401.
pub(super) const TOKEN_REEXCHANGE_INTERVAL: Duration = Duration::from_secs(1);
/// Origin of the `dsh web` child this run spawned: set right after the spawn
/// (its readiness probes need the cookie) and cleared when the child is
/// dropped or the spawn fails. The stored BrowserAuth cookie is attached only
/// for this origin, so another program on the port — or one squatting it
/// while the host is down — never receives a credential for the real host.
static TRUSTED_ORIGIN: Mutex<Option<String>> = Mutex::new(None);

pub(super) fn origin_trusted(origin: &str) -> bool {
    lock(&TRUSTED_ORIGIN).as_deref() == Some(origin)
}

fn distrust_origin(origin: &str) {
    let mut trusted = lock(&TRUSTED_ORIGIN);
    if trusted.as_deref() == Some(origin) {
        *trusted = None;
    }
}

// ==================== Credentials store ====================

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct HostCredentials {
    pub(super) cookie: String,
    pub(super) launch_token: String,
}

/// Per-origin credential file: `{"<origin>": {"cookie", "launchToken"}}`.
/// Keyed by origin because the cookie's BrowserAuth signature is bound to
/// the host:port authority — an origin change invalidates it by construction.
fn credentials_path() -> PathBuf {
    crate::paths::app_home().join("dsh-host-credentials.json")
}

pub(super) fn load_credentials(origin: &str) -> Option<HostCredentials> {
    let text = std::fs::read_to_string(credentials_path()).ok()?;
    let map: BTreeMap<String, HostCredentials> = serde_json::from_str(&text).ok()?;
    map.get(origin).cloned()
}

pub(super) fn store_credentials(origin: &str, credentials: HostCredentials) {
    let mut map: BTreeMap<String, HostCredentials> = std::fs::read_to_string(credentials_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    map.insert(origin.to_string(), credentials);
    match serde_json::to_string_pretty(&map) {
        Ok(content) => {
            if let Err(error) = crate::settings::atomic_write(&credentials_path(), &content) {
                eprintln!("[dsh] persisting host credentials failed: {error}");
            }
        }
        Err(error) => eprintln!("[dsh] serializing host credentials failed: {error}"),
    }
}

// ==================== Launch token ====================

/// Scan one line of host output for the one-time launch token the 0.1.2 host
/// prints (`dsh web: http://…/?token=<A-Za-z0-9_-]>`). Hand-rolled needle
/// scan — the token alphabet is URL-safe, no regex crate involved.
pub(super) fn extract_launch_token(line: &str) -> Option<String> {
    const NEEDLE: &str = "token=";
    let bytes = line.as_bytes();
    let mut from = 0;
    while let Some(rel) = line[from..].find(NEEDLE) {
        let at = from + rel;
        from = at + NEEDLE.len();
        // A real launch token sits in a query string: "?token=" / "&token=".
        if at > 0 && !matches!(bytes[at - 1], b'?' | b'&') {
            continue;
        }
        let rest = &line[from..];
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(rest.len());
        if end > 0 {
            return Some(rest[..end].to_string());
        }
    }
    None
}

/// Launched once per spawn: watches the child's output for the launch token
/// and swaps it for the auth cookie on first sight.
pub(super) struct TokenCapture {
    origin: String,
    /// Last launch token seen in the child's output, kept so the readiness
    /// loop can re-exchange it if the one-shot capture raced the listener.
    token: Mutex<Option<String>>,
    /// Guards against double exchange while an attempt (with its retries) is
    /// still in flight; reset if the exchange failed so a later line can
    /// retrigger.
    busy: AtomicBool,
    // Output drain tasks can outlive their child. Stop retries and discard
    // in-flight exchanges as soon as this particular spawn loses ownership.
    active: Mutex<bool>,
}

impl TokenCapture {
    pub(super) fn grant(origin: &str) -> Arc<Self> {
        *lock(&TRUSTED_ORIGIN) = Some(origin.to_string());
        Arc::new(Self {
            origin: origin.to_string(),
            token: Mutex::new(None),
            busy: AtomicBool::new(false),
            active: Mutex::new(true),
        })
    }

    pub(super) fn withdraw(&self) {
        *lock(&self.active) = false;
        distrust_origin(&self.origin);
    }

    pub(super) async fn capture(self: &Arc<Self>, line: &str) {
        if self.busy.swap(true, Ordering::Relaxed) {
            return;
        }
        let Some(token) = extract_launch_token(line) else {
            self.busy.store(false, Ordering::Relaxed);
            return;
        };
        *lock(&self.token) = Some(token);
        self.exchange_until_stored().await;
    }

    /// One re-exchange of the stored token; the readiness loop calls this
    /// while probes keep coming back 401. No-op when no token has been seen
    /// yet or an exchange is already in flight.
    pub(super) async fn reexchange_stored(self: &Arc<Self>) {
        if self.busy.swap(true, Ordering::Relaxed) {
            return;
        }
        if lock(&self.token).is_none() {
            self.busy.store(false, Ordering::Relaxed);
            return;
        }
        self.exchange_until_stored().await;
    }

    /// Exchange the stored token (with retries against a host that may still
    /// be binding) and persist the credentials. Resets `busy` on failure so a
    /// later line / loop tick can retry.
    async fn exchange_until_stored(self: &Arc<Self>) {
        let token = lock(&self.token).clone();
        let Some(token) = token else {
            self.busy.store(false, Ordering::Relaxed);
            return;
        };
        for _ in 0..TOKEN_EXCHANGE_ATTEMPTS {
            if !*lock(&self.active) {
                return;
            }
            if let Some(cookie) = exchange_token(&self.origin, &token).await {
                let active = lock(&self.active);
                if !*active {
                    return;
                }
                store_credentials(
                    &self.origin,
                    HostCredentials {
                        cookie,
                        launch_token: token,
                    },
                );
                return;
            }
            sleep(TOKEN_EXCHANGE_RETRY_INTERVAL).await;
        }
        eprintln!("[dsh] launch token exchange failed; keeping probe-driven fallback");
        self.busy.store(false, Ordering::Relaxed);
    }
}

/// Redirect-disabling client for the token exchange (same locality split as
/// `rpc::http_client`): the host answers `GET /?token=…` with 303 + set-cookie,
/// and following the redirect would drop the header we need.
fn exchange_client(origin: &str) -> &'static reqwest::Client {
    static LOCAL: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .connect_timeout(DESCRIBE_CONNECT_TIMEOUT)
            .timeout(DESCRIBE_TOTAL_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .expect("reqwest client")
    });
    static REMOTE: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .connect_timeout(DESCRIBE_CONNECT_TIMEOUT)
            .timeout(DESCRIBE_TOTAL_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("reqwest client")
    });
    if origin_is_local(origin) {
        &LOCAL
    } else {
        &REMOTE
    }
}

/// Token → cookie: `GET {origin}/?token=…` without redirects; 303 +
/// set-cookie yields the `name=value` pair (first attribute, before `;`).
async fn exchange_token(origin: &str, token: &str) -> Option<String> {
    let response = exchange_client(origin)
        .get(format!("{origin}/?token={token}"))
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::SEE_OTHER {
        return None;
    }
    let raw = response
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .next()?
        .to_str()
        .ok()?;
    let pair = raw.split(';').next()?.trim();
    (!pair.is_empty()).then(|| pair.to_string())
}

/// The persisted BrowserAuth cookie for `origin`, when this app holds one.
/// Host-session RPC (chat turns) rides the same credential chain as the
/// probes: cookie captured from the launch token, keyed by origin.
pub(crate) fn host_cookie(origin: &str) -> Option<String> {
    if !origin_trusted(origin) {
        return None;
    }
    load_credentials(origin).map(|credentials| credentials.cookie)
}
