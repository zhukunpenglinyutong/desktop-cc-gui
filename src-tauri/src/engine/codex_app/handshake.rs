//! Initialize, validate the sandbox, open a thread, then start one turn.
use super::plan::{
    check_plan_item, collaboration_mode, decision_collaboration, plan_collaboration,
};
use super::{
    approvals, non_blank, AppServer, DecisionCheck, Expect, TurnStarted, TurnView,
    PROVIDER_CHECK_FAILED, PROVIDER_CONFLICT, PROVIDER_MISSING, RESUME_TIMEOUT,
    RPC_HANDSHAKE_TIMEOUT, THREAD_TIMEOUT,
};
use crate::engine::{codex_read_only, images, EngineEvent, SendRequest, TurnCore, TurnState};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// `clientInfo` is required, but Codex treats `codex-backend` as a
/// non-originating client: it leaves the CLI's process-wide originator and UA
/// suffix untouched. Do not send the host's name or version here, or hard-code
/// a User-Agent that will drift from the CLI.
///
/// Known consequences (codex 0.167 source, recheck
/// `app-server/src/request_processors/initialize_processor.rs` on upgrades):
/// - The exemption list (`NON_ORIGINATING_CLIENT_NAMES`) exists since 0.131;
///   older CLIs adopt `codex-backend` as the originator.
/// - The default originator `codex_cli_rs` counts as first-party, which
///   unlocks skill MCP-dependency auto-install; `CodexEngine::host_command`
///   disables that feature.
/// - Since 0.157 a non-originating client never enables automatic browser
///   sign-in for gateway-OAuth providers: a missing or rejected gateway token
///   fails with "Gateway sign-in required" until the user signs in with Codex.
/// - Codex hooks receive `client: "codex-backend"`.
pub(super) fn initialize_params(experimental: bool) -> Value {
    json!({
        "clientInfo": { "name": "codex-backend", "version": "" },
        "capabilities": { "experimentalApi": experimental },
    })
}

/// `initialize` → thread → [plan-item verification] → `turn/start`, up to the
/// turn's acknowledgement. `decision` marks a plan-decision turn: the reviewed
/// plan item is re-fetched and compared first, and the turn starts in the
/// decision's collaboration mode instead of the request's plain model/effort.
/// `Ok(None)` means the turn already ended inside the ack window.
pub(super) async fn handshake_and_start(
    server: &mut AppServer,
    core: &TurnCore,
    state: &mut TurnState,
    view: &mut TurnView,
    req: &SendRequest,
    killed: &Arc<AtomicBool>,
    decision: Option<&DecisionCheck>,
    ack_timeout: Option<Duration>,
) -> Result<Option<TurnStarted>, String> {
    let mut handshake = Handshake {
        server,
        core,
        state,
        view,
        killed,
    };
    let result = handshake.start(req, decision, ack_timeout).await;
    if !matches!(result, Ok(Some(_))) {
        handshake.view.end_usage();
    }
    result
}

/// All startup requests share the turn's single reader and event destination.
struct Handshake<'a> {
    server: &'a mut AppServer,
    core: &'a TurnCore,
    state: &'a mut TurnState,
    view: &'a mut TurnView,
    killed: &'a AtomicBool,
}

struct OpenThread {
    id: String,
    model: Option<String>,
    effort: Option<String>,
    // An explicit null clears the tier. An absent field is unknown.
    service_tier: Option<Value>,
}

impl Handshake<'_> {
    async fn start(
        &mut self,
        req: &SendRequest,
        decision: Option<&DecisionCheck>,
        ack_timeout: Option<Duration>,
    ) -> Result<Option<TurnStarted>, String> {
        let manual = self.core.sink.is_chat()
            && !req.wsl
            && req.permission.as_deref() == Some("manual")
            && !req.native_compact
            && decision.is_none();

        self.initialize(req, manual, decision.is_some()).await?;
        let thread = self.open_thread(req, manual).await?;
        if req.native_compact && req.images.is_empty() {
            let tier = req.session_id.as_ref().and(req.service_tier.as_deref());
            return self.compact(thread, tier, ack_timeout).await;
        }
        // Verify a reviewed plan before submitting any new input.
        if let Some(check) = decision {
            self.verify_plan_item(&thread.id, check).await?;
        }
        let params = turn_params(req, &thread, decision)?;
        self.start_turn(thread.id, params, ack_timeout).await
    }

    async fn initialize(
        &mut self,
        req: &SendRequest,
        manual: bool,
        decision: bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + RPC_HANDSHAKE_TIMEOUT;
        // collaborationMode and the plan items are EXPERIMENTAL in the 0.154.0
        // schema: the client must opt into the experimental API to negotiate
        // them. If the server then refuses the fields, the rpc error fails the
        // turn — there is no degraded fallback.
        // Codex 0.150 requires this opt-in for `thread/resume.excludeTurns`;
        // the field is stable from 0.151, which also accepts the capability.
        // Experimental fields include the command's additional permissions.
        let experimental = manual
            || req.session_id.is_some()
            || codex_read_only::requested(req)
            || decision
            || req.permission.as_deref() == Some("plan");

        let initialized = self
            .required_reply("initialize", initialize_params(experimental), deadline)
            .await?;
        if codex_read_only::requested(req) {
            self.preflight(req, &initialized).await?;
        }
        Ok(())
    }

    async fn preflight(&mut self, req: &SendRequest, initialized: &Value) -> Result<(), String> {
        codex_read_only::validate_version(initialized)?;
        for (method, params) in [
            ("configRequirements/read", json!({})),
            (
                "config/read",
                json!({"cwd":req.workspace.to_string_lossy(),"includeLayers":true}),
            ),
        ] {
            let key = self.server.request(method, params).await?;
            let response = self
                .server
                .pump(
                    method,
                    Expect::Reply(&key),
                    Instant::now() + RPC_HANDSHAKE_TIMEOUT,
                    self.killed,
                    None,
                    (self.core, self.state, self.view),
                )
                .await?
                .ok_or("Codex isolation preflight ended without a response")?;
            if method == "configRequirements/read" {
                if response.get("requirements") != Some(&Value::Null) {
                    return Err(
                        "Codex read-only planning does not support managed requirements".into(),
                    );
                }
            } else {
                codex_read_only::validate_config(
                    &response,
                    self.view
                        .isolated_home
                        .as_deref()
                        .ok_or("Missing isolated Codex planning home")?,
                )?;
            }
        }

        Ok(())
    }

    // The GUI channel id is not a Codex provider id. Read the effective
    // selection in this process (including -c overrides and native config)
    // and discard all other fields before opening the thread.
    async fn resume_provider(
        &mut self,
        req: &SendRequest,
        deadline: Instant,
    ) -> Result<Option<String>, String> {
        let params = json!({
            "cwd": req.workspace.to_string_lossy(),
            "includeLayers": false,
            "excludeOrigins": true,
        });
        let reply = match self.required_reply("config/read", params, deadline).await {
            Ok(reply) => reply,
            // Older servers may not expose config/read.
            Err(error) if error.starts_with("rpc:-32601:") => return Ok(None),
            Err(_) => return Err(PROVIDER_CHECK_FAILED.into()),
        };
        match reply.pointer("/config/model_provider") {
            // Codex 0.180 explicitly reports null for its built-in default.
            Some(Value::Null) => Ok(Some("openai".into())),
            // A malformed successful reply is not an older server rejecting
            // the method. Don't submit the next turn on an unknown route.
            other => non_blank(other)
                .map(|id| Some(id.to_owned()))
                .ok_or_else(|| PROVIDER_CHECK_FAILED.into()),
        }
    }

    async fn open_thread(&mut self, req: &SendRequest, manual: bool) -> Result<OpenThread, String> {
        // Resuming re-attaches the conversation the app already holds; starting
        // opens a new one. Restate the policy on both paths: changing mode on
        // a resumed thread must not inherit the previous turn's reviewer.
        let deadline = Instant::now()
            + if req.session_id.is_some() {
                RESUME_TIMEOUT
            } else {
                THREAD_TIMEOUT
            };

        let (method, params) = thread_params(req, manual);
        // An omitted GUI channel selects the engine's current channel. The
        // running process is authoritative for both implicit and explicit
        // choices, including overrides and WSL's own configuration.
        let target = if req.session_id.is_some() && !codex_read_only::requested(req) {
            self.resume_provider(req, deadline).await?
        } else {
            None
        };
        let reply = self.required_reply(method, params, deadline).await;
        if let Some(selected) = target {
            // Codex pins the provider on resume. It may reject a missing
            // provider or succeed on the old one if both remain configured.
            // Stop before submitting any input, compact or plan decision.
            let required = match &reply {
                Ok(result) => {
                    let live = non_blank(result.get("modelProvider"));
                    let saved = non_blank(result.pointer("/thread/modelProvider"));
                    // Some versions report only one field. Conflicting or
                    // missing IDs cannot establish a safe destination.
                    if live.zip(saved).is_some_and(|(a, b)| a != b) {
                        return Err(PROVIDER_CHECK_FAILED.into());
                    }
                    Some(live.or(saved).ok_or(PROVIDER_CHECK_FAILED)?)
                }
                Err(error) => error.strip_prefix(PROVIDER_MISSING),
            };
            if let Some(required) = required.filter(|provider| *provider != selected) {
                // Only a known GUI channel can be offered as a fork target.
                let Some(channel) = req
                    .provider_id
                    .as_deref()
                    .filter(|id| !id.trim().is_empty())
                else {
                    return Err(reply.err().unwrap_or_else(|| PROVIDER_CHECK_FAILED.into()));
                };
                let payload = json!({
                    "requiredProvider": required,
                    "modelProvider": selected,
                    "providerId": channel,
                });
                return Err(format!("{PROVIDER_CONFLICT}{payload}"));
            }
        }
        let result = reply?;
        if codex_read_only::requested(req) {
            codex_read_only::validate_thread(&result)?;
        }
        let thread_id = result
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| req.session_id.clone())
            .ok_or_else(|| format!("{method} returned no thread id"))?;
        // WSL manual runs have no interactive permission grants. Do not
        // submit input if the remote CLI did not honor the read-only sandbox.
        if req.wsl
            && req.permission.as_deref() == Some("manual")
            && (result["sandbox"]["type"] != "readOnly" || result["approvalPolicy"] != "never")
        {
            return Err("CCGUI_CODEX_MANUAL_UNAVAILABLE: expected read-only and never".into());
        }
        if manual {
            if result["approvalPolicy"] != "on-request"
                || result["approvalsReviewer"] != "user"
                || result["sandbox"]["type"] != "readOnly"
            {
                return Err("CCGUI_CODEX_MANUAL_UNAVAILABLE: expected read-only, on-request and user review".into());
            }
            self.view.approvals = Some(approvals::Approvals::open(self.core)?);
        }
        self.view.thread_id = Some(thread_id.clone());
        self.core
            .dispatch_event(self.state, EngineEvent::SessionId(thread_id.clone()));

        Ok(self.report_settings(req, thread_id, &result))
    }

    fn report_settings(
        &mut self,
        req: &SendRequest,
        thread_id: String,
        result: &Value,
    ) -> OpenThread {
        // The request side of the response check: what this client asked for,
        // before the thread's own settings are known.
        if req.model.is_some() || req.effort.is_some() {
            self.core.dispatch_event(
                self.state,
                EngineEvent::Launch {
                    comparison_model: None,
                    model: req.model.clone(),
                    effort: req.effort.clone(),
                    // The thread's effective settings follow right below as the
                    // served side.
                    reports_served: true,
                },
            );
        }
        let thread_model = result
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(model) = thread_model.as_deref() {
            self.core
                .dispatch_event(self.state, EngineEvent::Model(model.to_string()));
        }
        let reported_effort = result
            .get("reasoningEffort")
            .or_else(|| result.pointer("/thread/reasoningEffort"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(effort) = req.effort.as_deref().or(reported_effort.as_deref()) {
            self.core
                .dispatch_event(self.state, EngineEvent::Effort(effort.to_string()));
        }
        // The thread's effective settings are the closest thing codex has to a
        // served selection: codex can clamp what it cannot honor, and a later
        // `model/rerouted` notification supersedes them.
        if thread_model.is_some() || reported_effort.is_some() {
            self.core.dispatch_event(
                self.state,
                EngineEvent::Served {
                    model: thread_model.clone(),
                    effort: reported_effort.clone(),
                },
            );
        }

        OpenThread {
            id: thread_id,
            model: thread_model,
            effort: reported_effort,
            service_tier: result
                .get("serviceTier")
                .filter(|v| v.is_null() || v.is_string())
                .cloned(),
        }
    }

    // Compaction has no turn/start. Once a settings write has gone out, wait
    // briefly for its ack even on Stop so we can undo a confirmed write.
    async fn set_compact_tier(
        &mut self,
        id: &str,
        tier: &Value,
        restore: bool,
    ) -> Result<(), String> {
        let method = "thread/settings/update";
        let key = self
            .server
            .request_checked(
                method,
                json!({"threadId": id, "serviceTier": tier}),
                (!restore).then_some(self.killed),
            )
            .await?;
        self.server
            .pump(
                method,
                Expect::Reply(&key),
                Instant::now() + super::INTERRUPT_SETTLE_TIMEOUT,
                &AtomicBool::new(false),
                None,
                (self.core, self.state, self.view),
            )
            .await?
            .ok_or("Codex closed before confirming the compaction tier")?;
        Ok(())
    }

    // Host-initiated compaction is a thread command, not a turn: the CLI
    // summarizes the existing context itself and never receives "/compact" as
    // a chat message (#1623). The reply is an empty ack (schema:
    // ThreadCompactStartResponse) and the summarization runs as a turn of the
    // CLI's own — items, `thread/tokenUsage/updated` and the terminal
    // `turn/completed` stream through the usual pump below. Either pump
    // can learn the turn id from `turn/started`, including during Stop.
    async fn compact(
        &mut self,
        thread: OpenThread,
        tier: Option<&str>,
        ack_timeout: Option<Duration>,
    ) -> Result<Option<TurnStarted>, String> {
        let change =
            tier.filter(|t| thread.service_tier.as_ref().and_then(Value::as_str) != Some(*t));
        if let Some(tier) = change {
            self.set_compact_tier(&thread.id, &json!(tier), false)
                .await?;
        }
        let mut started = TurnStarted {
            thread_id: thread.id,
            turn_id: None,
        };
        let method = "thread/compact/start";
        let request = self
            .server
            .request_checked(
                method,
                json!({"threadId": started.thread_id}),
                Some(self.killed),
            )
            .await;
        let sent = request.is_ok();
        let reply = match request {
            Err(error) => Err(error),
            Ok(key) => {
                self.view.begin_usage(true);
                self.server
                    .pump(
                        method,
                        Expect::Reply(&key),
                        ack_timeout.map(|limit| Instant::now() + limit),
                        self.killed,
                        Some(&mut started),
                        (self.core, self.state, self.view),
                    )
                    .await
            }
        };
        // Never roll back a possible live turn on disconnect or a lost ack.
        if let (Err(error), Some(_), Some(previous)) = (&reply, change, &thread.service_tier) {
            if started.turn_id.is_none()
                && ((!sent && error == super::CANCELLED) || error.starts_with("rpc:"))
            {
                self.set_compact_tier(&started.thread_id, previous, true)
                    .await
                    .map_err(|undo| format!("{error} (failed to restore Codex tier: {undo})"))?;
            }
        }
        Ok(reply?.map(|_| started))
    }

    async fn start_turn(
        &mut self,
        thread_id: String,
        turn_params: Value,
        ack_timeout: Option<Duration>,
    ) -> Result<Option<TurnStarted>, String> {
        let key = self
            .server
            .request_checked("turn/start", turn_params, Some(self.killed))
            .await?;
        self.view.begin_usage(false);
        // A fast turn can be over before its own acknowledgement is read, so an
        // ended pump here is a settled turn and not a missing reply.
        let Some(result) = self
            .server
            .pump(
                "turn/start",
                Expect::StartReply(&key),
                ack_timeout.map(|limit| Instant::now() + limit),
                self.killed,
                None,
                (self.core, self.state, self.view),
            )
            .await?
        else {
            return Ok(None);
        };
        if self.killed.load(Ordering::SeqCst) {
            return Err(super::CANCELLED.into());
        }
        if super::notifications::is_foreign_thread(self.view, &result) {
            return Err("Codex acknowledged a different thread".into());
        }
        if super::notifications::conflicting_turn_ids(&result) {
            return Err("Codex acknowledged conflicting turn ids".into());
        }
        let acknowledged = non_blank(result.pointer("/turn/id"));
        if let Some(observed) = self.view.turn_id.as_deref() {
            if self.view.approvals.is_some() && acknowledged != Some(observed) {
                return Err("Codex reported conflicting turn ids during approval".into());
            }
            if acknowledged.is_some_and(|id| id != observed) {
                return Err("Codex reported conflicting turn ids during startup".into());
            }
        }
        self.view.confirm_usage(self.core, self.state, acknowledged);
        let turn_id = self.view.turn_id.clone();
        Ok(Some(TurnStarted { thread_id, turn_id }))
    }
    /// `thread/turns/list` (itemsView=full) → [`check_plan_item`]: the reviewed
    /// final plan item must still be in the thread with an identical body.
    async fn verify_plan_item(
        &mut self,
        thread_id: &str,
        check: &DecisionCheck,
    ) -> Result<(), String> {
        let key = self
            .server
            .request(
                "thread/turns/list",
                json!({
                    "threadId": thread_id,
                    "itemsView": "full",
                    // The plan turn is the latest one; a small newest-first page
                    // covers it without walking history.
                    "limit": 16,
                    "sortDirection": "desc",
                }),
            )
            .await?;
        let page = self
            .server
            .pump(
                "thread/turns/list",
                Expect::Reply(&key),
                Instant::now() + RESUME_TIMEOUT,
                self.killed,
                None,
                (self.core, self.state, self.view),
            )
            .await?
            .ok_or_else(|| {
                "the codex app-server ended before thread/turns/list was answered".to_string()
            })?;
        check_plan_item(&page, &check.native_plan_id, &check.content_hash)
    }

    /// Initialization and thread open need a response. Turn start is
    /// different because its terminal frame may arrive before its reply.
    async fn required_reply(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<Value, String> {
        let key = self
            .server
            .request_checked(method, params, Some(self.killed))
            .await?;
        self.server
            .pump(
                method,
                Expect::Reply(&key),
                deadline,
                self.killed,
                None,
                (self.core, self.state, self.view),
            )
            .await?
            .ok_or_else(|| format!("the codex app-server ended before {method} was answered"))
    }
}

fn thread_params(req: &SendRequest, manual: bool) -> (&'static str, Value) {
    let (method, mut params) = thread_open_request(req.session_id.as_deref());
    params["cwd"] = json!(req.workspace.to_string_lossy());
    params["sandbox"] = json!(sandbox_for(req.permission.as_deref()));
    if manual {
        params["approvalPolicy"] = json!("on-request");
        params["approvalsReviewer"] = json!("user");
    } else {
        params["approvalPolicy"] = json!("never");
    }
    if codex_read_only::requested(req) {
        params["ephemeral"] = json!(true);
        params["dynamicTools"] = json!([]);
        params["selectedCapabilityRoots"] = json!([]);
        params["environments"] =
            json!([{"environmentId":"local","cwd":req.workspace.to_string_lossy()}]);
    }
    if let Some(model) = req.model.as_deref() {
        params["model"] = json!(model);
    }
    // thread/resume persists this override even when plan verification or
    // the provider check subsequently rejects the proposed turn.
    if let (None, Some(tier)) = (&req.session_id, &req.service_tier) {
        params["serviceTier"] = json!(tier);
    }
    if !codex_read_only::requested(req) {
        if let Some(effort) = req.effort.as_deref() {
            // Both request constructors return objects with no config. Keep
            // any existing keys if another private setting is added later.
            if params["config"].is_null() {
                params["config"] = json!({});
            }
            if let Some(config) = params.get_mut("config").and_then(Value::as_object_mut) {
                config.insert("model_reasoning_effort".to_string(), json!(effort));
            }
        }
    }
    (method, params)
}

fn turn_params(
    req: &SendRequest,
    thread: &OpenThread,
    decision: Option<&DecisionCheck>,
) -> Result<Value, String> {
    let thread_id = &thread.id;
    let thread_model = &thread.model;
    let reported_effort = &thread.effort;
    let mut turn_params = json!({ "threadId": thread_id, "input": turn_input(req) });
    if let (Some(_), Some(tier)) = (&req.session_id, &req.service_tier) {
        turn_params["serviceTier"] = json!(tier);
    }
    if codex_read_only::requested(req) {
        turn_params["approvalPolicy"] = json!("never");
        turn_params["sandboxPolicy"] = json!({"type":"readOnly","networkAccess":false});
    }
    if let Some(check) = decision {
        // Approve → one execution turn (mode "default"); RequestChanges → a
        // fresh planning turn carrying the feedback. The thread metadata has
        // no mode field, so the mode is restated explicitly and the settings
        // inherit the thread's current model/effort.
        turn_params["collaborationMode"] = decision_collaboration(
            check.mode,
            thread_model.as_deref(),
            reported_effort.as_deref(),
        )?;
    } else if req.permission.as_deref() == Some("plan") {
        // Planning turn (EXPERIMENTAL): collaborationMode takes precedence
        // over the top-level model/effort fields, so only one of the two
        // shapes is sent. A missing model is schema-invalid — fail closed.
        turn_params["collaborationMode"] = plan_collaboration(
            req.model.as_deref(),
            thread_model.as_deref(),
            req.effort.as_deref(),
        )?;
    } else if let Some(model) = req
        .session_id
        .as_ref()
        .filter(|_| !codex_read_only::requested(req))
        .and(req.model.as_deref().or(thread_model.as_deref()))
        .filter(|m| !m.trim().is_empty())
    {
        // An earlier planning turn left "Plan Mode until a developer message
        // ends it" in the thread; codex only appends that ending when a turn
        // restates the mode (measured on 0.169). Never-planned threads get one
        // harmless Default note, appended once.
        turn_params["collaborationMode"] = collaboration_mode(
            "default",
            model,
            req.effort.as_deref().or(reported_effort.as_deref()),
        );
    } else {
        if let Some(effort) = req.effort.as_deref() {
            turn_params["effort"] = json!(effort);
        }
        if let Some(model) = req.model.as_deref() {
            turn_params["model"] = json!(model);
        }
    }

    Ok(turn_params)
}

/// A resume reply is one NDJSON frame. Asking Codex to hydrate every prior
/// turn can make that otherwise valid frame exceed the host's safety bound.
/// `excludeTurns` only omits history from the reply; Codex still resumes its
/// own persisted context for the next turn.
pub(super) fn thread_open_request(session_id: Option<&str>) -> (&'static str, Value) {
    match session_id {
        Some(thread_id) => (
            "thread/resume",
            json!({ "threadId": thread_id, "excludeTurns": true }),
        ),
        None => ("thread/start", json!({})),
    }
}

/// Sandbox mode for the run's permission. Mirrors `codex.rs`, whose `_` arm is
/// also what `resolve_permission`'s first-supported fallback lands on, so an
/// unsupported mode here behaves exactly like it does on the exec path.
pub(super) fn sandbox_for(permission: Option<&str>) -> &'static str {
    match permission {
        Some("bypass") => "danger-full-access",
        Some("manual") => "read-only",
        Some(codex_read_only::PERMISSION) => "read-only",
        _ => "workspace-write",
    }
}

/// The turn's input blocks: the prompt, then one local-image block per
/// attachment. `localImage` (not `image`, which wants a URL) makes the CLI read
/// the file from disk; the path is absolutized against the workspace exactly as
/// the exec transport's `-i` argument is.
fn turn_input(req: &SendRequest) -> Vec<Value> {
    let mut input = vec![json!({ "type": "text", "text": req.prompt })];
    // The distro CLI resolves relative paths in its own cwd. Joining them
    // on a Windows host would introduce Windows separators into Linux paths.
    let workspace = if req.wsl {
        std::path::Path::new("")
    } else {
        &req.workspace
    };
    for raw in &req.images {
        if let Some(path) = images::absolutize_image_path(raw, workspace) {
            input.push(json!({ "type": "localImage", "path": path.to_string_lossy() }));
        }
    }
    input
}
