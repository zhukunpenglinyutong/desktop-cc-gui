//! Append ordinary user input to the one app-server turn that accepted it.
use super::{AppServer, SendRequest, TurnCore, TurnStarted, TurnState};
use crate::engine::{images, qoder_session::encode_ndjson, ProcessRegistry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::Mutex as TokioMutex;
use tokio::time::timeout;

const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
pub(super) const PREFIX: &str = "ccgui-steer-";
pub(super) const REJECTED: &str = "CCGUI_CODEX_STEER_REJECTED";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    run_id: String,
    session_id: String,
    turn_id: String,
    workspace_path: PathBuf,
    permission: String,
    prompt: String,
    image_paths: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Accepted,
    Unavailable,
    Rejected,
    Uncertain,
}

struct Target {
    session_id: String,
    turn_id: String,
    workspace: PathBuf,
    permission: String,
    killed: Arc<AtomicBool>,
    stdin: Arc<TokioMutex<Option<ChildStdin>>>,
}

#[derive(Default)]
pub(in crate::engine) struct ActiveTurns(Mutex<HashMap<String, Arc<Target>>>);

impl ActiveTurns {
    fn get(&self, run_id: &str) -> Option<Arc<Target>> {
        self.0.lock().ok()?.get(run_id).cloned()
    }
}

/// A dropped future must retire its own turn even when the driver is aborted.
pub(super) struct Lease<'a> {
    turns: &'a ActiveTurns,
    run_id: &'a str,
    target: Arc<Target>,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if let Ok(mut turns) = self.turns.0.lock() {
            if turns
                .get(self.run_id)
                .is_some_and(|target| Arc::ptr_eq(target, &self.target))
            {
                turns.remove(self.run_id);
            }
        }
    }
}

pub(super) fn open<'a>(
    core: &'a TurnCore,
    state: &mut TurnState,
    req: &SendRequest,
    started: &TurnStarted,
    server: &AppServer,
    killed: &Arc<AtomicBool>,
) -> Option<Lease<'a>> {
    if !core.sink.is_chat()
        || req.wsl
        || req.native_compact
        || req.no_tools
        || req.allowed_tools.is_some()
        || req.computer_use == Some(true)
        || req.effort.as_deref() != Some("persistent")
        || killed.load(Ordering::SeqCst)
    {
        return None;
    }
    let (thread_id, turn_id) = started.interrupt_target()?;
    if thread_id.is_empty() || turn_id.is_empty() {
        return None;
    }
    let turns = core.registry.codex_turns();
    let target = Arc::new(Target {
        session_id: thread_id.to_owned(),
        turn_id: turn_id.to_owned(),
        workspace: req.workspace.clone(),
        permission: req.permission.clone().unwrap_or_else(|| "auto".into()),
        killed: Arc::clone(killed),
        stdin: Arc::clone(&server.stdin),
    });
    turns
        .0
        .lock()
        .ok()?
        .insert(core.run_id.clone(), Arc::clone(&target));
    let lease = Lease {
        turns,
        run_id: &core.run_id,
        target,
    };
    state.push(core, "codex_steer_ready", json!(turn_id));
    Some(lease)
}

fn frame(target: &Target, request: &Request, id: &str) -> Result<Value, Outcome> {
    if target.session_id != request.session_id
        || target.turn_id != request.turn_id
        || target.workspace != request.workspace_path
        || target.permission != request.permission
        || target.killed.load(Ordering::SeqCst)
    {
        return Err(Outcome::Unavailable);
    }
    if request.prompt.trim().is_empty() && request.image_paths.is_empty() {
        return Err(Outcome::Rejected);
    }
    let mut input = Vec::new();
    if !request.prompt.is_empty() {
        input.push(json!({ "type": "text", "text": request.prompt }));
    }
    for raw in &request.image_paths {
        let path =
            images::absolutize_image_path(raw, &target.workspace).ok_or(Outcome::Rejected)?;
        input.push(json!({ "type": "localImage", "path": path.to_string_lossy() }));
    }
    Ok(json!({
        "jsonrpc": "2.0", "id": id, "method": "turn/steer",
        "params": { "threadId": target.session_id, "expectedTurnId": target.turn_id, "input": input }
    }))
}

struct PendingReply<'a> {
    registry: &'a ProcessRegistry,
    run: &'a str,
    id: &'a str,
    frame_complete: bool,
}

impl Drop for PendingReply<'_> {
    fn drop(&mut self) {
        if self.frame_complete {
            self.registry.remove_pending_rpc_reply(self.run, self.id);
        } else {
            // A partial JSON line retires this writer and all of its pending replies.
            self.registry.settle_pending_rpc_replies(self.run);
        }
    }
}

pub(in crate::engine) async fn send(registry: &ProcessRegistry, request: Request) -> Outcome {
    let turns = registry.codex_turns();
    let run = &request.run_id;
    let Some(target) = turns.get(run) else {
        return Outcome::Unavailable;
    };
    // Enter the FIFO writer before assigning an ID or encoding a large prompt.
    let Ok(mut guard) = timeout(REPLY_TIMEOUT, target.stdin.lock()).await else {
        return Outcome::Unavailable;
    };
    if guard.is_none() {
        return Outcome::Unavailable;
    }
    let id = format!("{PREFIX}{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
    let message = match frame(&target, &request, &id) {
        Ok(message) => message,
        Err(status) => return status,
    };
    let Ok(bytes) = encode_ndjson(&message) else {
        return Outcome::Rejected;
    };
    if target.killed.load(Ordering::SeqCst)
        || !turns
            .get(run)
            .is_some_and(|current| Arc::ptr_eq(&target, &current))
    {
        return Outcome::Unavailable;
    }
    let Ok(reply) = registry.register_pending_rpc_reply(run, &id) else {
        return Outcome::Unavailable;
    };
    let mut pending = PendingReply {
        registry,
        run,
        id: &id,
        frame_complete: false,
    };
    // Keep the pipe out of circulation until the newline has been flushed.
    // Dropping this future during write_all must close the pipe, too.
    let Some(mut stdin) = guard.take() else {
        return Outcome::Unavailable;
    };
    let write = timeout(REPLY_TIMEOUT, async {
        stdin.write_all(&bytes).await?;
        stdin.flush().await
    })
    .await;
    if !matches!(write, Ok(Ok(()))) {
        return Outcome::Uncertain;
    }
    pending.frame_complete = true;
    *guard = Some(stdin);
    drop(guard);
    match timeout(REPLY_TIMEOUT, reply).await {
        Ok(Ok(Ok(value))) if value["turnId"].as_str() == Some(target.turn_id.as_str()) => {
            Outcome::Accepted
        }
        Ok(Ok(Err(error))) if error == REJECTED => Outcome::Rejected,
        _ => Outcome::Uncertain,
    }
}

#[cfg(test)]
mod tests;
