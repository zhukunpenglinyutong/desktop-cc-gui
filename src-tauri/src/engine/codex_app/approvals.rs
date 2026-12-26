//! The app-server pump owns every decision and timeout. An IPC caller can
//! choose once, but never supplies a JSON-RPC id, command or grant payload.
use super::{AppServer, Handled, TurnCore, TurnState};
use crate::engine::codex_approval::{self, Approval};
use crate::engine::qoder_session::jsonrpc_result_response;
use crate::engine::registry::{ProcessRegistry, ToolPermissionDecision};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;

struct Pending {
    rpc_id: Value,
    method: String,
    params: Value,
    stale: bool,
    approval: Approval,
}

pub(super) struct Approvals {
    registry: Arc<ProcessRegistry>,
    run_id: String,
    pub(super) decisions: mpsc::Receiver<ToolPermissionDecision>,
    pending: HashMap<String, Pending>,
    // One app-server connection per run. Different callbacks on the same
    // command can share an itemId, but the RPC request ids must be distinct.
    seen: HashSet<Value>,
    // File approval requests omit the actual patch. Only display the matching
    // live item's changes, never a stale patch or an agent-supplied summary.
    patches: HashMap<String, Value>,
}

impl Drop for Approvals {
    fn drop(&mut self) {
        self.decisions.close();
        if let Ok(mut senders) = self.registry.5.lock() {
            if senders
                .get(&self.run_id)
                .is_some_and(mpsc::Sender::is_closed)
            {
                senders.remove(&self.run_id);
            }
        }
    }
}

pub(super) enum Action {
    Answer(ToolPermissionDecision),
    Expire(String),
}

impl Approvals {
    pub(super) fn open(core: &TurnCore) -> Result<Self, String> {
        let (sender, decisions) = mpsc::channel(8);
        core.registry
            .5
            .lock()
            .map_err(|_| "tool permission state is poisoned")?
            .insert(core.run_id.clone(), sender);
        Ok(Self {
            registry: core.registry.clone(),
            run_id: core.run_id.clone(),
            decisions,
            pending: HashMap::new(),
            seen: HashSet::new(),
            patches: HashMap::new(),
        })
    }

    pub(super) fn request(
        &mut self,
        core: &TurnCore,
        state: &mut TurnState,
        method: &str,
        id: &Value,
        params: &Value,
    ) -> Option<Handled> {
        if !(id.is_i64() || id.is_u64() || id.as_str().is_some_and(|s| !s.is_empty())) {
            return None;
        }
        if !self.seen.insert(id.clone()) {
            // An identical retransmission needs no second answer. The same
            // id with different content invalidates the original prompt.
            if let Some(p) = self.pending.values_mut().find(|p| p.rpc_id == *id) {
                p.stale |= p.method != method || p.params != *params;
            }
            return Some(Handled::Ignore);
        }
        let item_id = params["itemId"].as_str().filter(|s| !s.trim().is_empty())?;
        let approval = if method == "item/fileChange/requestApproval" {
            let mut with_patch = params.clone();
            with_patch["changes"] = self.patches.get(item_id)?.clone();
            codex_approval::parse(method, &with_patch)?
        } else {
            codex_approval::parse(method, params)?
        };
        let entry = self.registry.get(&self.run_id)?;
        if entry.killed.load(Ordering::SeqCst) || state.saw_done || state.saw_error {
            return None;
        }
        let key = format!("codex-approval-{}", uuid::Uuid::new_v4());
        entry
            .questions
            .lock()
            .ok()?
            .insert(key.clone(), json!({"codexPermission":true}));
        core.announce_tool_permission(
            state,
            &key,
            approval.tool_name,
            Some(item_id),
            &approval.input,
        );
        self.pending.insert(
            key,
            Pending {
                rpc_id: id.clone(),
                method: method.to_owned(),
                params: params.clone(),
                stale: false,
                approval,
            },
        );
        Some(Handled::Parked)
    }

    fn update_patch(&mut self, id: &str, changes: &Value) {
        // Compare only on a patch event, never on each streamed token. A
        // second update reverting the first cannot revive a stale prompt.
        for p in self.pending.values_mut() {
            if p.approval.tool_name == "fileChange" && p.params["itemId"] == id {
                p.stale |= p.approval.input["changes"] != *changes;
            }
        }
        self.patches.insert(id.to_owned(), changes.clone());
    }

    pub(super) fn observe(
        &mut self,
        core: &TurnCore,
        state: &mut TurnState,
        method: &str,
        params: &Value,
    ) {
        match method {
            "serverRequest/resolved" => {
                self.pending.retain(|key, p| {
                    if p.rpc_id != params["requestId"] {
                        return true;
                    }
                    core.settle_tool_permission(state, key, None);
                    false
                });
            }
            "item/started" if params["item"]["type"] == "fileChange" => {
                let item = &params["item"];
                if let Some(id) = item["id"].as_str() {
                    self.update_patch(id, &item["changes"]);
                }
            }
            "item/fileChange/patchUpdated" => {
                if let Some(id) = params["itemId"].as_str() {
                    self.update_patch(id, &params["changes"]);
                }
            }
            "item/completed" => {
                if let Some(id) = params["item"]["id"].as_str() {
                    self.patches.remove(id);
                    self.pending.retain(|key, p| {
                        if p.params["itemId"] != id {
                            return true;
                        }
                        core.settle_tool_permission(state, key, None);
                        false
                    });
                }
            }
            _ => {}
        }
    }

    pub(super) fn expiration(
        &self,
        state: &TurnState,
    ) -> impl std::future::Future<Output = Option<Action>> + 'static {
        let stale = self
            .pending
            .iter()
            .find(|(_, p)| p.stale)
            .map(|(key, _)| key.clone());
        let deadline = state.next_permission_deadline();
        async move {
            if let Some(key) = stale {
                return Some(Action::Expire(key));
            }
            let (key, when) = deadline?;
            tokio::time::sleep_until(when).await;
            Some(Action::Expire(key))
        }
    }

    pub(super) async fn resolve(
        &mut self,
        action: Action,
        server: &AppServer,
        core: &TurnCore,
        state: &mut TurnState,
        killed: &AtomicBool,
    ) -> Result<(), String> {
        let (key, choice, reply) = match action {
            Action::Answer(d) => (d.request_id, Some(d.allow), Some(d.reply)),
            Action::Expire(key) => (key, None, None),
        };
        let Some(pending) = self.pending.remove(&key) else {
            if let Some(reply) = reply {
                let _ = reply.send(Err("Codex approval is no longer pending".into()));
            }
            return Ok(());
        };
        let frame = jsonrpc_result_response(
            &pending.rpc_id,
            pending.approval.decision(choice == Some(true)),
        );
        let result = tokio::time::timeout(
            super::ASYNC_QUESTION_REPLY_TIMEOUT,
            server.write_checked(&frame, Some(killed)),
        )
        .await
        .map_err(|_| "Codex approval response timed out".to_string())?;
        if result.is_ok() {
            core.settle_tool_permission(state, &key, choice);
        }
        if let Some(reply) = reply {
            let _ = reply.send(result.clone());
        }
        result
    }
}
