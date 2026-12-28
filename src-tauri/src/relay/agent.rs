//! Dial, retry and publish status for a single relay generation.

use std::future::Future;
use tauri::Manager;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::{session::serve, set_connected, set_error};

/// Pause before redialing after a dropped socket: long enough for the Worker
/// to finish recycling the old connection, short enough that a phone reload
/// barely notices.
const REDIAL_DELAY_MS: u64 = 1_000;
/// Ceiling for the redial backoff. A dial that fails is retried for as long as
/// the switch is on — see `run_agent` — so the pause has to stay bounded.
const REDIAL_MAX_MS: u64 = 30_000;
/// Deadline for one dial. `connect_async` has no built-in timeout, so a
/// half-open Worker would otherwise park the agent task in the handshake
/// forever and the stop watch would never be observed; a dial that outlives
/// this is just a failed attempt and falls into the normal backoff.
pub(super) const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Backoff before the next dial: 1s, 2s, 4s … capped. Attempt 0 (the redial
/// right after a live socket died) waits the base delay, which is also what
/// keeps a Worker that accepts and immediately closes from being a hot loop.
pub(super) fn redial_delay(attempt: u32) -> std::time::Duration {
    let shift = attempt.saturating_sub(1).min(5);
    std::time::Duration::from_millis((REDIAL_DELAY_MS << shift).min(REDIAL_MAX_MS))
}

/// Dial until a socket comes up or `stop` flips; `None` means stopped. A dial
/// that fails is reported — with its attempt count, so a switch that is being
/// retried unattended shows progress rather than looking stuck — and then
/// retried: the Worker is a service on the internet, so "not answering right
/// now" is what an outage looks like, and ending the session there turned a
/// Cloudflare blip into a manual repair. Only `stop` ends this loop.
pub(super) async fn redial_until_connected<S, F, Fut>(
    stop: &mut watch::Receiver<bool>,
    mut dial: F,
    mut on_failure: impl FnMut(u32, String),
) -> Option<S>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<S, String>>,
{
    let mut attempt = 0u32;
    loop {
        if *stop.borrow() {
            return None;
        }
        // Race the dial against the stop watch and its deadline: the switch
        // ends the loop (biased so a socket won as the switch flips is never
        // served), a hung handshake ends as one failed attempt.
        let dialed = tokio::select! {
            biased;
            _ = stop.changed() => None,
            result = tokio::time::timeout(CONNECT_TIMEOUT, dial()) => {
                Some(match result {
                    Ok(outcome) => outcome,
                    Err(_) => Err(format!("连接超时（{} 秒）", CONNECT_TIMEOUT.as_secs())),
                })
            }
        };
        match dialed {
            None => return None,
            Some(Ok(socket)) => {
                // The switch may have flipped while the handshake finished.
                if *stop.borrow() {
                    return None;
                }
                return Some(socket);
            }
            Some(Err(error)) => {
                attempt = attempt.saturating_add(1);
                on_failure(attempt, error);
            }
        }
        if *stop.borrow() {
            return None;
        }
        tokio::select! {
            _ = tokio::time::sleep(redial_delay(attempt)) => {}
            _ = stop.changed() => return None,
        }
    }
}

/// Keeps the agent socket up. A socket that lived and then died is redialed —
/// a blip on the desktop's uplink should not cost the phone its link — and a
/// dial that never comes up is retried on a capped backoff. Nothing but
/// switching the relay off stops it: retries follow the running tunnel and are
/// **not** gated on 无人值守, which only decides whether a launch dials at all.
pub(super) async fn run_agent(
    app: tauri::AppHandle,
    agent: String,
    mut stop: watch::Receiver<bool>,
    generation: u64,
) {
    loop {
        if *stop.borrow() {
            return;
        }
        let connected = redial_until_connected(
            &mut stop,
            || {
                let agent = agent.clone();
                async move {
                    // A bad address used to end the session; it is a
                    // configuration error the user sees in the switch's tooltip,
                    // not a reason to stop watching for a fix.
                    let request = agent
                        .into_client_request()
                        .map_err(|e| format!("中继地址无效：{e}"))?;
                    tokio_tungstenite::connect_async(request)
                        .await
                        .map_err(|e| e.to_string())
                }
            },
            |attempt, error| {
                set_connected(&app, generation, false);
                set_error(
                    &app,
                    generation,
                    format!("连接中继失败，第 {attempt} 次重试：{error}"),
                );
            },
        )
        .await;
        let Some((socket, _)) = connected else {
            return;
        };
        set_error(&app, generation, String::new());
        set_connected(&app, generation, true);
        serve(
            socket,
            || app.state::<crate::AppState>().web.bridge_port(),
            &mut stop,
        )
        .await;
        set_connected(&app, generation, false);
        if *stop.borrow() {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_millis(REDIAL_DELAY_MS)) => {}
            _ = stop.changed() => return,
        }
    }
}
