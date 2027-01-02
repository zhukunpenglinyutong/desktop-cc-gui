//! Plan decisions reserve the run before launching the peer and release
//! it on every startup failure. Only an acknowledged turn detaches.
use super::plan::{decision_spec, PLAN_STALE_PREFIX};
use super::{
    handshake_and_start, pump_turn_to_end, settle, spawn_app_server, terminal_message,
    DecisionCheck, SpawnedCodex, TurnStarted, TurnView, RESUME_TIMEOUT,
};
use crate::engine::plan_review::{self, PlanDecision, PlanReview};
use crate::engine::qoder_session::teardown;
use crate::engine::{
    codex_read_only, BuiltCommand, ChildEntry, Engine, SendRequest, TurnCore, TurnState,
    VirtualRunGuard,
};
use rusqlite::OptionalExtension;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// The channel the planning session ran on (recorded per session by the
/// frontend's session memory): the decision turn must re-attach with the same
/// credentials, or thread/resume would land on the default backend.
fn session_provider_id(db: &crate::db::Db, session_id: &str) -> Option<String> {
    let conn = db.0.lock();
    conn.query_row(
        "SELECT provider_id FROM session_providers WHERE engine='codex' AND session_id=?1",
        rusqlite::params![session_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
}

/// Codex next_turn plan approval executor — the backbone's respond_plan_review
/// NextTurn branch calls this AFTER the CAS claimed the submission.
///
/// Semantics: re-attach to the review's thread, prove the reviewed final plan
/// item is still there with an identical body (thread/resume +
/// thread/turns/list itemsView=full), then atomically start ONE new turn —
/// Approve: collaborationMode "default" with the fixed execution instruction;
/// RequestChanges: collaborationMode "plan" with the feedback text. `Ok(())`
/// means the server acknowledged the new turn (its streaming finishes in a
/// detached task, registered as a new run under the same session id). Any
/// `Err` means no turn was created: a stale plan expires the claimed revision
/// here (it may not keep waiting with a stale body); every other failure is
/// the backbone's revert_submission case, decision intent preserved.
pub(crate) async fn run_plan_decision(
    state: &crate::AppState,
    review: &PlanReview,
    decision: PlanDecision,
    feedback: Option<&str>,
) -> Result<(), String> {
    let spec = decision_spec(review, decision, feedback)?;
    let thread_id = review.session_id.trim().to_string();
    let check = DecisionCheck {
        mode: spec.mode,
        native_plan_id: spec.native_plan_id,
        content_hash: review.content_hash.clone(),
    };

    let (req, built) =
        decision_command(state, review, &thread_id, spec.prompt, spec.permission).await?;
    let entry = decision_entry();

    let core = TurnCore {
        prompt_suggestions: false,
        sink: Arc::clone(&state.sink),
        registry: Arc::clone(&state.processes),
        engine_id: "codex".to_string(),
        run_id: entry.run_id.clone(),
        db: Some(Arc::clone(&state.db)),
        followup: None,
    };
    let run = DecisionRun::new(core, &entry);
    let reader_abort = Arc::clone(&entry.reader_abort);
    if let Err(error) =
        reserve_plan_decision(&state.processes, &thread_id, entry, &built.command, &req).await
    {
        crate::engine::cleanup_staged_files(&built.cleanup_files);
        return Err(error);
    }
    let mut turn_state = TurnState::new(Some(thread_id));
    let mut view = TurnView::default();
    // A RequestChanges turn plans again: its new plan item becomes the next
    // revision of the same planId. An execution turn must never produce one.
    view.plan_mode = decision == PlanDecision::RequestChanges;
    view.workspace = review.workspace_path.clone();

    // Phase A (synchronous): spawn → initialize → resume → verify → one
    // atomic turn/start. Only a server-acknowledged turn returns Ok.
    let (spawned, started) = match run
        .start(&mut turn_state, &mut view, &req, built, &check)
        .await
    {
        Ok(spawned) => spawned,
        Err(error) => {
            if error.starts_with(PLAN_STALE_PREFIX) {
                // The reviewed body is gone or changed: the claimed revision
                // may not survive this. Expire it here — the backbone's
                // revert_submission then no-ops on the non-submitting status.
                let _ = plan_review::expire_reviews(
                    &state.db,
                    &[(review.plan_id.clone(), review.revision)],
                );
            }
            return Err(error);
        }
    };

    // Phase B (detached): the turn exists — stream it to its end and settle
    // like any other app-server run.
    let task = tokio::spawn(run.finish(req.session_id, spawned, started, turn_state, view));
    let _ = reader_abort.set(task.abort_handle());
    Ok(())
}

// Rebuild the launch exactly like a send on this session would: same
// binary, same channel (the decision turn re-attaches to the thread, and
// the thread's backend only answers with the planning session's
// credentials), same service tier.
async fn decision_command(
    state: &crate::AppState,
    review: &PlanReview,
    thread_id: &str,
    prompt: String,
    permission: String,
) -> Result<(SendRequest, BuiltCommand), String> {
    crate::config::ensure_engine_enabled("codex")?;
    let settings = crate::settings::read_settings().unwrap_or_default();
    let bin = crate::engine::engine_bin(&settings, "codex");
    let provider_id = session_provider_id(&state.db, thread_id);
    let provider = crate::config::resolve_provider("codex", provider_id.as_deref())?;
    let channel_env = provider
        .as_ref()
        .map(|provider| crate::provider_files::channel_env("codex", provider))
        .transpose()?
        .unwrap_or_default();
    let req = SendRequest {
        session_id: Some(thread_id.to_owned()),
        workspace: PathBuf::from(&review.workspace_path),
        wsl: false,
        prompt,
        // 内部校验 spawn:不属于任何插件回合,没有可注入的贡献。
        prompt_contributions: Vec::new(),
        native_compact: false,
        images: Vec::new(),
        // Settings inherit the thread's reported model/effort instead.
        model: None,
        effort: None,
        service_tier: settings.codex_service_tier.clone(),
        permission: Some(permission),
        additional_dirs: state.db.granted_roots().unwrap_or_default(),
        provider_id,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
    };
    let mut built = crate::engine::codex::CodexEngine.host_command(&req, &bin)?;
    built.command.current_dir(&req.workspace);
    for (key, value) in &channel_env {
        built.command.env(key, value);
    }
    if let Some(provider) = provider.as_ref() {
        crate::engine::codex::apply_channel(&mut built.command, provider, &channel_env, &req)?;
    }
    crate::engine::codex_provider_env::apply(&mut built.command).await;

    Ok((req, built))
}

// Register like send_host_stream does: the entry routes interrupts and
// question answers for the new run; the session alias lets the frontend
// stop it by conversation id. Registration precedes the spawn so a Stop
// landing inside the start window still settles the turn.
fn decision_entry() -> ChildEntry {
    let run_id = uuid::Uuid::new_v4().to_string();
    let killed = Arc::new(AtomicBool::new(false));
    let reader_abort = Arc::new(std::sync::OnceLock::new());
    let pid = crate::engine::next_virtual_pid();
    ChildEntry {
        child: None,
        pid,
        run_id,
        killed,
        reader_abort,
        stdin: None,
        questions: Arc::new(Mutex::new(HashMap::new())),
        plans: Arc::new(Mutex::new(HashMap::new())),
    }
}

pub(super) async fn reserve_plan_decision(
    processes: &Arc<crate::engine::ProcessRegistry>,
    thread_id: &str,
    entry: ChildEntry,
    command: &tokio::process::Command,
    req: &SendRequest,
) -> Result<(), String> {
    {
        let mut map = processes.0.lock().map_err(|e| e.to_string())?;
        processes.ensure_session_not_editing(Some(thread_id))?;
        if crate::engine::registry::active_run_count(&map) >= crate::engine::MAX_CONCURRENT_RUNS {
            return Err(format!(
                "too many concurrent runs ({}); wait for one to finish",
                crate::engine::MAX_CONCURRENT_RUNS
            ));
        }
        map.insert(entry.run_id.clone(), entry.clone());
        map.entry(thread_id.to_string())
            .or_insert_with(|| entry.clone());
    }

    // The image rewrite is best-effort and must not run before the editing
    // lock and concurrency slot have accepted this decision. Otherwise a
    // rejected approval could still mutate the rollout.
    let codex_home = crate::engine::codex_home_for_command(command);
    let reserved =
        crate::history::codex_image_budget::current_attachment_chars(&req.images, &req.workspace);
    crate::history::codex_image_budget::limit_rollout(
        &codex_home,
        req.session_id.as_deref(),
        reserved,
    )
    .await
    .inspect_err(|_| processes.remove_run_if_pid(&entry.run_id, entry.pid))
}

pub(super) struct DecisionRun {
    _registry_guard: VirtualRunGuard,
    core: TurnCore,
    killed: Arc<AtomicBool>,
    pid: u32,
}

impl DecisionRun {
    /// The IPC caller can disappear after reservation, during startup, or
    /// before the detached task is first polled. Keep the same guard across
    /// that hand-off so both registry keys are released on cancellation.
    pub(super) fn new(core: TurnCore, entry: &ChildEntry) -> Self {
        let guard =
            VirtualRunGuard::new(Arc::clone(&core.registry), core.run_id.clone(), entry.pid);
        Self {
            core,
            killed: Arc::clone(&entry.killed),
            pid: entry.pid,
            _registry_guard: guard,
        }
    }

    /// Decision turn, phase A: everything up to and including the `turn/start`
    /// acknowledgement. On error the process tree is torn down, the run is
    /// settled (so its events end honestly) and the registry keys are gone.
    pub(super) async fn start(
        &self,
        state: &mut TurnState,
        view: &mut TurnView,
        req: &SendRequest,
        built: BuiltCommand,
        check: &DecisionCheck,
    ) -> Result<(SpawnedCodex, Option<TurnStarted>), String> {
        let core = &self.core;
        let virtual_pid = self.pid;
        let killed = &self.killed;
        let BuiltCommand {
            mut command,
            cleanup_files,
            ..
        } = built;
        let _staging_guard = codex_read_only::StagedHomeGuard(cleanup_files);
        let mut spawned = match spawn_app_server(&mut command, &req.workspace) {
            Ok(spawned) => spawned,
            Err(error) => {
                // Nothing was ever emitted for this run, so there is nothing to
                // settle — just drop the registrations made above.
                core.registry.remove_if_pid(&core.run_id, virtual_pid);
                if let Some(session_id) = req.session_id.as_deref() {
                    core.registry.remove_if_pid(session_id, virtual_pid);
                }
                return Err(error);
            }
        };
        view.exit_unconfirmed = true;
        core.registry
            .set_stdin(&core.run_id, Arc::clone(&spawned.server.stdin));
        // The ack is immediate by protocol; bound it like a resume, not like a
        // turn — the caller (an IPC handler) is waiting on this phase.
        let started = handshake_and_start(
            &mut spawned.server,
            core,
            state,
            view,
            req,
            killed,
            Some(check),
            Some(RESUME_TIMEOUT),
        )
        .await;
        let started = match started {
            Ok(started) => started,
            Err(error) => {
                let error = terminal_message(error, &spawned.stderr_buf);
                teardown(&mut spawned.child).await;
                view.exit_unconfirmed = !matches!(spawned.child.try_wait(), Ok(Some(_)));
                settle(
                    core,
                    state,
                    view,
                    Err(error.clone()),
                    killed,
                    virtual_pid,
                    req.session_id.clone(),
                )
                .await;
                return Err(error);
            }
        };
        Ok((spawned, started))
    }

    /// Decision turn, phase B: the turn was created — stream it to its terminal
    /// notification, tear the tree down and settle exactly like an ordinary run.
    async fn finish(
        self,
        preassigned_session_id: Option<String>,
        mut spawned: SpawnedCodex,
        started: Option<TurnStarted>,
        mut state: TurnState,
        mut view: TurnView,
    ) {
        let Self {
            core,
            killed,
            pid: virtual_pid,
            _registry_guard,
        } = self;
        let result = match started {
            Some(started) => {
                pump_turn_to_end(
                    &mut spawned.server,
                    &core,
                    &mut state,
                    &mut view,
                    &started,
                    &killed,
                )
                .await
            }
            // The turn ended inside its own ack window.
            None => Ok(()),
        };
        teardown(&mut spawned.child).await;
        view.exit_unconfirmed = !matches!(spawned.child.try_wait(), Ok(Some(_)));
        let result = result.map_err(|error| terminal_message(error, &spawned.stderr_buf));
        settle(
            &core,
            &mut state,
            &view,
            result,
            &killed,
            virtual_pid,
            preassigned_session_id,
        )
        .await;
    }
}
