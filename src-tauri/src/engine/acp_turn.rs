//! Single-turn ACP children. Qoder's login watcher and OMP's long-lived
//! daemon own different transports; only the framed RPC primitives are shared.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::process::Command;

use super::pi_family::omp_acp;
use super::qoder_session::{
    acp_terminal_message, answer_agent_request, finish_acp_turn, initialize_params,
    jsonrpc_result_response, project_session_update, prompt_blocks, spawn_piped_acp, teardown,
    AcpLine, AcpProcess, AcpTurnView, PROMPT_TIMEOUT, RPC_HANDSHAKE_TIMEOUT, SESSION_NEW_TIMEOUT,
    SESSION_RESUME_TIMEOUT,
};
use super::{
    grok_acp, kimi_acp, minimax_acp, BuiltCommand, EngineEvent, SendRequest, TurnCore, TurnState,
    VirtualRunGuard,
};

/// Setup requests never park a card or send a cancellation frame. Only the
/// prompt has a router and a cancellable session id.
pub(super) struct Handshake<'a> {
    process: &'a mut AcpProcess,
    killed: &'a AtomicBool,
}

impl<'a> Handshake<'a> {
    pub(super) fn new(process: &'a mut AcpProcess, killed: &'a AtomicBool) -> Self {
        Self { process, killed }
    }

    pub(super) async fn call(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.process
            .routed(method, params, timeout, self.killed, None, &mut |_| None)
            .await
    }

    pub(super) async fn initialize(&mut self, params: Value) -> Result<(), String> {
        self.call("initialize", params, RPC_HANDSHAKE_TIMEOUT)
            .await
            .map(drop)
    }

    pub(super) async fn set_option(
        &mut self,
        session_id: &str,
        key: &str,
        value: &str,
    ) -> Result<Value, String> {
        self.call(
            "session/set_config_option",
            json!({ "sessionId": session_id, "configId": key, "value": value }),
            RPC_HANDSHAKE_TIMEOUT,
        )
        .await
    }

    pub(super) async fn set_mode(&mut self, session_id: &str, mode: &str) -> Result<(), String> {
        self.call(
            "session/set_mode",
            json!({ "sessionId": session_id, "modeId": mode }),
            RPC_HANDSHAKE_TIMEOUT,
        )
        .await
        .map(drop)
    }
}

/// A single owner for staging, stdin handoff, child teardown and settlements.
/// Drop guards cover cancellation even while awaiting an RPC or teardown.
pub(super) async fn run_acp_turn(
    core: TurnCore,
    mut req: SendRequest,
    mut built: BuiltCommand,
    killed: Arc<AtomicBool>,
    virtual_pid: u32,
) {
    let _artifacts = super::send::LaunchArtifacts::take(&mut built);
    let guard = VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), virtual_pid);
    let plan = core.engine_id == "omp";
    if core.engine_id == "kimi" {
        req.model = kimi_acp::selected_model(req.model.as_deref(), &built.command);
    }
    let mut state = TurnState::new(if plan { None } else { req.session_id.clone() });
    // OMP approval waits cannot be restored across processes. Also reject
    // here, before spawn, even if command construction was bypassed.
    let result = if plan && req.session_id.is_some() {
        Err(omp_acp::RESUME_REFUSAL.to_owned())
    } else {
        drive(&core, &mut state, &req, &mut built.command, &killed).await
    };
    super::reader::settle_pending_cards(&core, &mut state, virtual_pid);
    let (outcome, usage) = match result {
        Ok(usage) => (Ok(()), usage),
        Err(error) => (Err(error), None),
    };
    finish_acp_turn(&core, &mut state, &killed, outcome, usage);
    // OMP historically keeps its activity signal through the final flush.
    if plan {
        core.registry.remove_run_if_pid(&core.run_id, virtual_pid);
    } else {
        drop(guard);
    }
    core.sink.flush();
}

async fn drive(
    core: &TurnCore,
    state: &mut TurnState,
    req: &SendRequest,
    command: &mut Command,
    killed: &AtomicBool,
) -> Result<Option<Value>, String> {
    let mut spawned = spawn_piped_acp(command, &core.engine_id, &req.workspace)?;
    // Answer paths need this handle before the first handshake frame.
    core.registry
        .set_stdin(&core.run_id, Arc::clone(&spawned.acp.stdin));
    let acp = &mut spawned.acp;
    let result = match core.engine_id.as_str() {
        "omp" => omp_acp::handshake_and_prompt(acp, core, state, req, killed).await,
        "grok" => ChatDriver::Grok.prompt(acp, core, state, req, killed).await,
        "kimi" => ChatDriver::Kimi.prompt(acp, core, state, req, killed).await,
        "minimax" => {
            ChatDriver::MiniMax
                .prompt(acp, core, state, req, killed)
                .await
        }
        _ => unreachable!("unexpected single-turn ACP engine"),
    };
    // These CLIs remain resident after prompt completion, including RPC errors.
    teardown(&mut spawned.child).await;
    result.map_err(|error| acp_terminal_message(error, &spawned.stderr_buf))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChatDriver {
    Grok,
    Kimi,
    MiniMax,
}

pub(super) const MAX_SAFE_TOKENS: u64 = (1_u64 << 53) - 1;

fn token_count(value: &Value) -> Option<u64> {
    value.as_u64().filter(|&count| count <= MAX_SAFE_TOKENS)
}

/// Both Kimi and MiniMax report current occupancy, never cumulative spend,
/// in ACP usage_update. Keep the window visible to older gauge consumers.
pub(super) fn usage_update(params: &Value) -> Option<Value> {
    let context = super::qoder_session::usage_update(params)?;
    token_count(&context["input_tokens"])?;
    let size = token_count(&context["model_context_window"])?;
    Some(json!({
        "model_context_window": size,
        "context_usage": context
    }))
}

impl ChatDriver {
    async fn attach(
        self,
        setup: &mut Handshake<'_>,
        req: &SendRequest,
    ) -> Result<(String, Value), String> {
        let base_params = || json!({ "cwd": req.workspace.to_string_lossy(), "mcpServers": [] });
        let mut params = base_params();
        if let Some(id) = &req.session_id {
            params["sessionId"] = json!(id);
            let reply = setup
                .call("session/load", params, SESSION_RESUME_TIMEOUT)
                .await;
            match reply {
                Ok(result) => return Ok((self.session_id(&result, Some(id))?, result)),
                // Kimi must resume the requested session. Grok and MiniMax
                // may start afresh after an expired session, never on stop.
                Err(error) if self == Self::Kimi || setup.killed.load(Ordering::SeqCst) => {
                    return Err(error)
                }
                Err(_) => params = base_params(),
            }
        }
        match self {
            Self::Kimi => {
                params["additionalDirectories"] =
                    json!(kimi_acp::existing_additional_dirs(&req.additional_dirs).await?)
            }
            Self::MiniMax => {
                let dirs = minimax_acp::existing_dirs(&req.additional_dirs).await;
                if !dirs.is_empty() {
                    params["additionalDirectories"] = json!(dirs);
                }
            }
            Self::Grok => {}
        }
        let result = setup
            .call("session/new", params, SESSION_NEW_TIMEOUT)
            .await?;
        Ok((self.session_id(&result, req.session_id.as_deref())?, result))
    }

    fn session_id(self, value: &Value, previous: Option<&str>) -> Result<String, String> {
        // Only Grok accepts "id" as a session id. Kimi keeps the requested id
        // on load and requires its exact, untrimmed spelling on session/new.
        if self == Self::Kimi {
            return previous
                .or_else(|| value["sessionId"].as_str().filter(|s| !s.is_empty()))
                .map(str::to_owned)
                .ok_or_else(|| "Kimi session handshake returned no sessionId".to_owned());
        }
        let engine = if self == Self::Grok {
            "grok"
        } else {
            "MiniMax"
        };
        let id = value
            .get("sessionId")
            .or_else(|| value.get("session_id"))
            .or_else(|| {
                if self == Self::Grok {
                    value.get("id")
                } else {
                    None
                }
            })
            .or_else(|| value.pointer("/_meta/sessionId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty());
        id.or(previous)
            .map(str::to_owned)
            .ok_or_else(|| format!("{engine} session handshake returned no sessionId"))
    }

    async fn prompt(
        self,
        acp: &mut AcpProcess,
        core: &TurnCore,
        state: &mut TurnState,
        req: &SendRequest,
        killed: &AtomicBool,
    ) -> Result<Option<Value>, String> {
        let mut setup = Handshake::new(acp, killed);
        setup
            .initialize(if self == Self::Kimi {
                kimi_acp::initialization()
            } else {
                initialize_params()
            })
            .await?;
        let (session_id, mut config) = self.attach(&mut setup, req).await?;
        // Kimi emits its negotiated effort before the id; MiniMax emits its
        // id even when applying a config later fails.
        if self == Self::Kimi {
            if let Some(value) =
                kimi_acp::configure(&mut setup, req, &session_id, &mut config).await?
            {
                core.dispatch_event(state, EngineEvent::Effort(value));
            }
        }
        core.dispatch_event(state, EngineEvent::SessionId(session_id.clone()));
        let blocks = if self == Self::MiniMax {
            minimax_acp::apply_session_config(&mut setup, &session_id, &config, req, core, state)
                .await?;
            minimax_acp::prompt_blocks(&req.prompt, &req.images, &req.workspace)
        } else {
            prompt_blocks(&req.prompt, &req.images, &req.workspace)?
        };
        let mut view = AcpTurnView::default();
        let mut router = |line: &AcpLine| match line {
            AcpLine::Notification { method, params } if method == "session/update" => {
                self.session_update(core, state, &mut view, params);
                None
            }
            // Returning None parks the question. Only its registry answer
            // may write the frame; unsupported MiniMax forms decline now.
            AcpLine::AgentRequest { id, method, params } => match (self, method.as_str()) {
                (Self::Kimi, "elicitation/create") => {
                    kimi_acp::park_question(core, state, id, params)
                }
                (Self::MiniMax, "elicitation/create") => {
                    Some(jsonrpc_result_response(id, json!({"action":"decline"})))
                }
                (Self::MiniMax, "session/request_permission") => {
                    minimax_acp::park_permission(core, state, id, params)
                }
                (Self::Grok | Self::Kimi, grok_acp::ASK_METHOD) => {
                    grok_acp::park_question(core, state, id, params)
                }
                _ => Some(answer_agent_request(&req.workspace, id, method, params)),
            },
            _ => None,
        };
        let result = acp
            .routed(
                "session/prompt",
                json!({ "sessionId": session_id, "prompt": blocks }),
                PROMPT_TIMEOUT,
                killed,
                Some(&session_id),
                &mut router,
            )
            .await?;
        Ok(self.prompt_result(core, state, view, &result))
    }

    fn session_update(
        self,
        core: &TurnCore,
        state: &mut TurnState,
        view: &mut AcpTurnView,
        params: &Value,
    ) {
        if matches!(self, Self::Kimi | Self::MiniMax) {
            if let Some(usage) = usage_update(params) {
                // Dispatch immediately: this report can carry the measured
                // generation span even if the output count arrives in _meta.
                view.last_usage = Some(usage.clone());
                core.dispatch_event(state, EngineEvent::Usage(usage));
                return;
            }
        }
        project_session_update(core, state, view, params);
    }

    fn prompt_result(
        self,
        core: &TurnCore,
        state: &mut TurnState,
        view: AcpTurnView,
        result: &Value,
    ) -> Option<Value> {
        let Some(mut bill) = self.prompt_usage(result) else {
            return view.last_usage;
        };
        if let Some(context) = view.last_usage {
            bill["context_usage"] = context["context_usage"].clone();
            bill["model_context_window"] = context["model_context_window"].clone();
        }
        // Emit the bill once. finish_acp_turn echoes the same report in done.
        core.dispatch_event(state, EngineEvent::Usage(bill.clone()));
        Some(bill)
    }

    /// MiniMax may report only usage_update. Grok/Kimi also include cache
    /// reads in _meta; the frontend names those tokens cacheRead.
    fn prompt_usage(self, result: &Value) -> Option<Value> {
        if self == Self::MiniMax {
            return minimax_acp::prompt_usage(result);
        }
        let meta = result.get("_meta")?;
        let input = token_count(&meta["inputTokens"]);
        let output = token_count(&meta["outputTokens"]);
        let total = match token_count(&meta["totalTokens"]) {
            Some(n) => n,
            None => input? + output?,
        };
        let mut usage = json!({});
        if total <= MAX_SAFE_TOKENS {
            usage["totalTokens"] = json!(total);
        }
        if let Some(n) = input {
            usage["inputTokens"] = json!(n);
        }
        if let Some(n) = output {
            usage["outputTokens"] = json!(n);
        }
        if let Some(n) = token_count(&meta["cachedReadTokens"]) {
            usage["cacheRead"] = json!(n);
        }
        Some(usage)
    }
}

#[cfg(test)]
pub(super) mod tests;
