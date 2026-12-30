use super::*;

use crate::engine::reader::frame::Frame;
use crate::engine::registry::ToolPermissionDecision;

enum ReadAction {
    Line(Vec<u8>),
    Again,
    Stop,
}

type ReplyTasks = tokio::task::JoinSet<(String, bool)>;

struct Output {
    pipe: Pipe,
    exit_rx: tokio::sync::oneshot::Receiver<()>,
    child_exited: bool,
}

struct Pipe {
    reader: BufReader<ChildStdout>,
    line_buf: Vec<u8>,
}

struct Control {
    poll: tokio::time::Interval,
    decisions: Option<tokio::sync::mpsc::Receiver<ToolPermissionDecision>>,
    declines: ReplyTasks,
    frame: Frame,
    usage: UsageMonitor,
}

#[derive(Default)]
struct UsageMonitor {
    // Only the stream's own thread id (thread.started) may open the log: a
    // resumed run's preassigned id can name a thread the CLI is no longer
    // writing to, and tailing that file would miss this run's reports.
    stream_session_id: bool,
    // The CLI writes the rollout at thread start, so the open normally
    // succeeds on the first tick. Bound the retries anyway: each one walks
    // the whole `sessions/**` tree, and a run whose home is not the one being
    // written would walk it every tick for the length of the turn.
    tail_attempts: u32,
    usage_tail: Option<codex_usage::UsageTail>,
}

impl UsageMonitor {
    fn tick(&mut self, ctx: &RunContext, state: &mut TurnState) {
        if let Some(tail) = self.usage_tail.as_mut() {
            for usage in tail.poll() {
                ctx.dispatch_event(state, EngineEvent::Usage(usage));
            }
        } else if self.stream_session_id && self.tail_attempts < 20 {
            // The CLI creates the log a moment after the thread
            // id arrives. Attempt every tick rather than backing
            // off: the tail starts at the file's end, so any wait
            // here is a window in which a record lands unread.
            self.tail_attempts += 1;
            self.usage_tail = state
                .native_session_id
                .as_deref()
                .and_then(codex_usage::UsageTail::open);
        }
    }

    fn before_terminal(
        &mut self,
        ctx: &RunContext,
        state: &mut TurnState,
        event: &mut EngineEvent,
    ) {
        // Flush the final rollout records BEFORE done/error. Sending them
        // afterwards made observers adopt the already-finished run again.
        if matches!(event, EngineEvent::Done { .. } | EngineEvent::Error(_))
            && !state.saw_done
            && !state.saw_error
        {
            if let Some(tail) = self.usage_tail.as_mut() {
                for usage in tail.poll() {
                    ctx.dispatch_event(state, EngineEvent::Usage(usage));
                }
                if let EngineEvent::Done {
                    usage: Some(usage), ..
                } = event
                {
                    *usage = tail.with_window(usage);
                }
            }
        }
    }
}

impl Pipe {
    async fn next_input(
        &mut self,
        ctx: &RunContext,
        state: &mut TurnState,
        frame: &mut Frame,
        can_switch: bool,
        child_exited: bool,
    ) -> Option<std::io::Result<LineRead>> {
        let handoff = !matches!(frame, Frame::Idle);
        let queued = matches!(frame, Frame::Queued(_));
        let frame_ready = queued || matches!(frame, Frame::Staged { .. });
        if queued && can_switch {
            None
        } else if (handoff || state.followup_rx.is_some()) && !child_exited {
            tokio::select! {
                biased;
                line = read_line_capped(&mut self.reader, &mut self.line_buf) => Some(line),
                request = async { state.followup_rx.as_mut()?.await.ok() }, if !handoff && can_switch => {
                    state.followup_rx = None;
                    if let Some(request) = request {
                        if let Some(mut request) = begin_claude_frame(ctx, state, request) {
                            if request.stdin.is_some() && request.payload.is_some() {
                                *frame = Frame::Writing {
                                    write: Box::pin(stage_claude_frame(request)),
                                    needs_reply: false,
                                };
                            } else {
                                request.stdin = None;
                                request.payload = None;
                                *frame = Frame::Staged {
                                    request,
                                    needs_reply: false,
                                };
                            }
                        }
                    }
                    None
                }
                Some((request, needs_reply)) = async {
                    match frame {
                        Frame::Writing { write, needs_reply } => Some((write.await, *needs_reply)),
                        _ => None,
                    }
                } => {
                    *frame = Frame::Staged { request, needs_reply };
                    None
                }
                _ = std::future::ready(()), if frame_ready && can_switch => None,
            }
        } else {
            Some(read_line_capped(&mut self.reader, &mut self.line_buf).await)
        }
    }
}

impl Control {
    async fn read(
        &mut self,
        ctx: &mut RunContext,
        state: &mut TurnState,
        output: &mut Output,
        stderr_reset: Option<&StderrReset>,
    ) -> ReadAction {
        let can_commit =
            state.saw_done || (state.awaiting_followup && state.pending_background_tasks > 0);
        if !self.frame.prepare(ctx, state, can_commit).await {
            return ReadAction::Stop;
        }
        let Self {
            frame,
            declines,
            decisions,
            poll,
            usage,
        } = self;
        let child_exited = output.child_exited;
        let is_codex = ctx.core.engine_id == "codex";
        let queued = matches!(frame, Frame::Queued(_));
        let frame_ready = queued || matches!(frame, Frame::Staged { .. });
        let followup_deadline = state.followup_deadline;
        // read_line_capped 可在半行处让出执行权，此时仍不能把剩余字节归入新轮。
        let can_switch = can_commit && output.pipe.line_buf.is_empty() && !child_exited;
        let deadline = state.next_permission_deadline();
        let prediction_deadline = state.prompt_suggestion_deadline;
        let read = tokio::select! {
            _ = async { tokio::time::sleep_until(prediction_deadline.unwrap()).await }, if prediction_deadline.is_some() => {
                ctx.core.expire_prompt_suggestion(state);
                return ReadAction::Again;
            }
            // 已经到达的自动续答优先于待投递消息。只在驻留时排序，不影响其他引擎和权限超时。
            action = output.pipe.next_input(ctx, state, frame, can_switch, child_exited) => match action {
                Some(line) => line,
                None => {
                    if frame_ready && can_switch && output.pipe.line_buf.is_empty() {
                        frame.commit(ctx, state, stderr_reset, queued).await;
                    }
                    return ReadAction::Again;
                }
            },
            Some(()) = async {
                tokio::time::sleep_until(followup_deadline?).await;
                Some(())
            } => {
                ctx.dispatch_event(state, EngineEvent::Error("CCGUI_FOLLOWUP_TIMEOUT".into()));
                return ReadAction::Stop;
            }
            Some(reply) = declines.join_next(), if !declines.is_empty() => {
                match reply {
                    Ok((_, true)) => {}
                    Ok((owner, false)) if owner != ctx.core.run_id => {}
                    _ => {
                        ctx.dispatch_event(state, EngineEvent::Error("CCGUI_FOLLOWUP_REPLY_FAILED".into()));
                        return ReadAction::Stop;
                    }
                }
                return ReadAction::Again;
            }
            Some(decision) = async { decisions.as_mut()?.recv().await }, if !child_exited => {
                let verdict = if decision.allow { Ok(()) } else { Err(ToolDenial::User) };
                let result = ctx.core.resolve_tool_permission(
                    state, &decision.request_id, verdict,
                ).await;
                let _ = decision.reply.send(result);
                return ReadAction::Again;
            }
            Some(request_id) = async {
                let (id, deadline) = deadline?;
                tokio::time::sleep_until(deadline).await;
                Some(id)
            }, if !child_exited => {
                if let Err(error) = ctx.core.resolve_tool_permission(state, &request_id, Err(ToolDenial::Timeout)).await {
                    ctx.dispatch_event(state, EngineEvent::Error(error));
                    return ReadAction::Stop;
                }
                return ReadAction::Again;
            },
            _ = &mut output.exit_rx, if !child_exited => {
                output.child_exited = true;
                settle::sweep_after_exit(ctx);
                return ReadAction::Again;
            }
            _ = poll.tick(), if is_codex && !state.saw_done && !state.saw_error => {
                usage.tick(ctx, state);
                return ReadAction::Again;
            }
            _ = tokio::time::sleep(POST_EXIT_DRAIN), if child_exited => return ReadAction::Stop,
        };
        classify_read(ctx, state, read)
    }
}
fn classify_read(
    ctx: &RunContext,
    state: &mut TurnState,
    read: std::io::Result<LineRead>,
) -> ReadAction {
    match read {
        Ok(LineRead::Line(bytes)) => ReadAction::Line(bytes),
        Ok(LineRead::Eof) => ReadAction::Stop,
        Ok(LineRead::TooLong) => {
            // A line this large is never a real event — the engine is
            // stuck writing garbage. Settle the turn as a terminal
            // error; dispatch also kills the process tree off-thread.
            ctx.dispatch_event(
                state,
                EngineEvent::Error(format!(
                    "{} emitted a line over {} MiB without a newline; run terminated",
                    ctx.core.engine_id,
                    MAX_LINE_BYTES / (1024 * 1024),
                )),
            );
            ReadAction::Stop
        }
        Err(_) => ReadAction::Stop,
    }
}

fn parse_output(ctx: &RunContext, state: &mut TurnState, line: Vec<u8>) -> Vec<EngineEvent> {
    let text = String::from_utf8_lossy(&line);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    state.saw_any_output = true;
    if !(state.saw_done && ctx.core.prompt_suggestions_active()) {
        crate::engine::activity::output(&ctx.core.run_id, &ctx.core.engine_id);
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        if let Some(deadline) = state.followup_deadline.as_mut() {
            if value["type"] == "system" && value["subtype"] == "api_retry" {
                let delay =
                    std::time::Duration::from_millis(value["retry_delay_ms"].as_u64().unwrap_or(0));
                if let Some(next) =
                    (tokio::time::Instant::now() + FOLLOWUP_START_TIMEOUT).checked_add(delay)
                {
                    *deadline = (*deadline).max(next);
                }
            }
        }
    } else {
        // Every engine protocol here is NDJSON: a non-JSON line is
        // off-protocol diagnostics (clap usage errors, shell wrapper
        // complaints, node crashes) that no parse_line would keep.
        ring_push(&ctx.stdout_plain_buf, &format!("{trimmed}\n"));
    }
    let mut events = Vec::new();
    ctx.engine_impl.parse_line(trimmed, &mut events);
    events
}

async fn prepare_background_turn(
    ctx: &RunContext,
    state: &mut TurnState,
    child_exited: bool,
    handoff: bool,
    event: &EngineEvent,
) -> bool {
    // A parked Claude turn keeps stdin alive for its background tasks.
    // Finish their pending callbacks before publishing the visible Done.
    if matches!(event, EngineEvent::Done { .. })
        && !child_exited
        && state.pending_background_tasks > 0
        && ctx.core.followup.is_some()
    {
        while let Some(request_id) = state.permission_deadlines.keys().next().cloned() {
            if let Err(error) = ctx
                .core
                .resolve_tool_permission(state, &request_id, Err(ToolDenial::Unshown))
                .await
            {
                ctx.dispatch_event(state, EngineEvent::Error(error));
                return false;
            }
        }
        if !handoff && ctx.core.prompt_suggestions && !state.prediction_init_rejected {
            // 驻留期间 CLI 可能自行续答，在公布可复用状态前先暂停预测。
            let off = crate::engine::prompt_suggestions::claude_prediction_control(false);
            let write = ctx.core.registry.write_line(&ctx.core.run_id, off);
            if !matches!(
                tokio::time::timeout(PREDICTION_EXIT_GRACE, write).await,
                Ok(Ok(()))
            ) {
                eprintln!("[claude] failed to pause predictions on the background process");
            }
        }
    }
    true
}

fn decline_hidden_question(
    ctx: &RunContext,
    state: &TurnState,
    handoff: bool,
    event: &EngineEvent,
    declines: &mut ReplyTasks,
) -> bool {
    // No interactive card can be answered on a parked or retiring
    // Claude run. Deny before registering it as awaiting user input.
    if ctx.core.engine_id == "claude" && (state.awaiting_followup || handoff) {
        if let EngineEvent::Question { request_id, .. } = event {
            let line = crate::engine::claude::tool_permission_response(
                request_id,
                "AskUserQuestion",
                Err(ToolDenial::Unshown),
            );
            let owner = ctx.core.run_id.clone();
            let write = ctx.core.registry.write_line(&owner, line.to_string());
            declines.spawn(async move {
                let sent = tokio::time::timeout(READER_SETTLE_GRACE, write).await;
                (owner, matches!(sent, Ok(Ok(()))))
            });
            return true;
        }
    }
    false
}

async fn resume_parked(
    output: &mut Output,
    ctx: &mut RunContext,
    state: &mut TurnState,
    parked: ParkedCodeBuddy,
    workspace: Option<&str>,
    stderr_reset: Option<&StderrReset>,
    idle_exit: &mut Option<tokio::sync::watch::Sender<()>>,
) -> bool {
    let (entry, mut resume, exited) = parked;
    *idle_exit = Some(exited);
    let deadline = tokio::time::sleep(crate::engine::codebuddy::IDLE_TIMEOUT);
    tokio::pin!(deadline);
    let next = loop {
        tokio::select! {
            biased;
            _ = &mut deadline => break None,
            _ = &mut output.exit_rx, if !output.child_exited => {
                output.child_exited = true;
                settle::sweep_after_exit(ctx);
                break None;
            }
            // Drain the previous turn before accepting a prompt. A cancelled
            // read can leave a prefix in line_buf even with an empty reader.
            line = read_line_capped(&mut output.pipe.reader, &mut output.pipe.line_buf) => {
                if !matches!(line, Ok(LineRead::Line(_))) {
                    break None;
                }
                // A noisy idle process must not starve an already waiting sender.
                // Dropping the request before writing permits a clean relaunch.
                if !matches!(resume.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)) {
                    break None;
                }
            }
            next = &mut resume => {
                if !output.pipe.line_buf.is_empty() || !output.pipe.reader.buffer().is_empty() {
                    break None;
                }
                break next.ok();
            }
        }
    };
    if let Some(next) = next {
        if accept_parked(ctx, state, &entry, next, workspace, stderr_reset, idle_exit).await {
            return true;
        }
    }
    if let Some(stdin) = entry.stdin {
        stdin.lock().await.take();
    }
    if !output.child_exited {
        let pid = ctx.pid;
        #[cfg(unix)]
        if pid != 0 {
            kill_process_group(pid);
        }
        #[cfg(windows)]
        if let Some(job) = ctx._tree_guard.take() {
            drop(job);
        } else if pid != 0 {
            let _ = tokio::task::spawn_blocking(move || kill_process_group(pid)).await;
        }
    }
    false
}

async fn accept_parked(
    ctx: &mut RunContext,
    state: &mut TurnState,
    entry: &crate::engine::registry::ChildEntry,
    next: crate::engine::codebuddy::ResumeTurn,
    workspace: Option<&str>,
    stderr_reset: Option<&StderrReset>,
    idle_exit: &mut Option<tokio::sync::watch::Sender<()>>,
) -> bool {
    if next.killed.load(std::sync::atomic::Ordering::SeqCst)
        || !reset_process_diagnostics(ctx, stderr_reset).await
        || next.killed.load(std::sync::atomic::Ordering::SeqCst)
    {
        return false;
    }
    let Some(complete) = write_codebuddy_prompt(entry, next.payload).await else {
        return false;
    };
    if !ctx
        .core
        .registry
        .activate_codebuddy(&next.run_id, &next.session_id, &next.killed, entry)
    {
        return false;
    }
    *idle_exit = None;
    crate::engine::activity::end(&ctx.core.run_id);
    ctx.core.run_id = next.run_id;
    ctx.killed = next.killed;
    ctx.preassigned_session_id = Some(next.session_id);
    ctx.comparison_model = next.comparison_model;
    if let Some(handle) = entry.reader_abort.get() {
        let _ = next.reader_abort.set(handle.clone());
    }
    if let Some(workspace) = workspace {
        crate::mcp::register_run(&ctx.core.run_id, workspace);
    }
    let _ = next.accept.send(());
    *state = begin_process_turn(ctx);
    if complete && !ctx.killed.load(std::sync::atomic::Ordering::SeqCst) {
        return true;
    }
    crate::mcp::mark_run_ended(&ctx.core.run_id);
    false
}

fn open_output(stdout: ChildStdout, ctx: &RunContext) -> Output {
    // codex reports usage into its own session log instead of the stdout
    // stream (the stream only carries it with `turn.completed`), so a long
    // turn would otherwise show nothing until it ended. Poll that log
    // alongside the stream once the thread id is known. `read_line_capped`
    // is what makes the select safe: partial bytes stay in the caller-owned
    // buffer across polls, so a tick landing mid-line consumes and drops
    // nothing, and one runaway line can't grow without bound.
    let reader = BufReader::new(stdout);
    let line_buf = Vec::new();
    // Pipe EOF alone cannot settle a run: a background grandchild that
    // inherited stdout keeps the pipe open after the CLI's death and parked
    // this loop forever — wait()/registry cleanup never ran and the run's
    // slots leaked. Watch the child directly; once it exits, reads are
    // bounded by silence. Sweep owned descendants before draining so a
    // chatty grandchild cannot renew the wait with each new line.
    // The watcher reaps the child early, so the post-loop wait() returns the
    // cached status; kill()/kill_all() signal the process group directly
    // when try_lock finds this waiter holding the child lock.
    let (exit_tx, exit_rx) = tokio::sync::oneshot::channel::<()>();
    {
        let child = Arc::clone(&ctx.child);
        tokio::spawn(async move {
            let mut guard = child.lock().await;
            let _ = guard.wait().await;
            let _ = exit_tx.send(());
        });
    }
    Output {
        pipe: Pipe { reader, line_buf },
        exit_rx,
        child_exited: false,
    }
}

fn open_control(ctx: &RunContext) -> Control {
    let mut poll = tokio::time::interval(std::time::Duration::from_millis(500));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let decisions = if ctx.core.engine_id == "claude" && ctx.core.sink.is_chat() {
        let (sender, receiver) = tokio::sync::mpsc::channel(8);
        if let Ok(mut senders) = ctx.core.registry.5.lock() {
            senders.insert(ctx.core.run_id.clone(), sender);
        }
        Some(receiver)
    } else {
        None
    };

    Control {
        poll,
        decisions,
        frame: Frame::Idle,
        usage: UsageMonitor::default(),
        // A decline may have to wait for a partial user frame to release stdin.
        // Keep draining stdout and surface a failed reply to its original owner.
        declines: tokio::task::JoinSet::new(),
    }
}

pub(crate) async fn run_process_reader(
    stdout: ChildStdout,
    mut ctx: RunContext,
    signature: Option<([u8; 32], String)>,
    stderr_reset: Option<StderrReset>,
    slash_catalog: Option<Arc<crate::slash_commands::snapshot::Catalog>>,
    #[cfg(windows)] new_agy_workspace: Option<String>,
) {
    let (signature, workspace) = signature.unzip();
    let mut output = open_output(stdout, &ctx);
    let mut idle_exit = None;
    let mut state = begin_process_turn(&ctx);
    state.slash_catalog = slash_catalog;
    #[cfg(windows)]
    {
        state.new_agy_workspace = new_agy_workspace;
    }
    let mut control = open_control(&ctx);
    'read: loop {
        let read = control
            .read(&mut ctx, &mut state, &mut output, stderr_reset.as_ref())
            .await;
        let line = match read {
            ReadAction::Again => continue,
            ReadAction::Stop => break,
            ReadAction::Line(line) => line,
        };
        let events = parse_output(&ctx, &mut state, line);
        control.usage.stream_session_id |= events
            .iter()
            .any(|event| matches!(event, EngineEvent::SessionId(_)));
        for mut event in events {
            control.usage.before_terminal(&ctx, &mut state, &mut event);
            let handoff = !matches!(control.frame, Frame::Idle);
            if !prepare_background_turn(&ctx, &mut state, output.child_exited, handoff, &event)
                .await
            {
                break 'read;
            }
            control.frame.note_control_request(&event);
            if decline_hidden_question(&ctx, &state, handoff, &event, &mut control.declines) {
                continue;
            }
            let idle = match (&event, signature) {
                (EngineEvent::Done { session_id, .. }, Some(signature))
                    if !output.child_exited
                        && !state.saw_done
                        && !state.saw_error
                        && state.pending_background_tasks == 0 =>
                {
                    session_id
                        .as_ref()
                        .or(state.native_session_id.as_ref())
                        .and_then(|id| park_codebuddy(&ctx, id, signature))
                }
                _ => None,
            };
            ctx.core
                .dispatch(&mut state, event, idle.is_some() || handoff);
            if let Some(parked) = idle {
                if resume_parked(
                    &mut output,
                    &mut ctx,
                    &mut state,
                    parked,
                    workspace.as_deref(),
                    stderr_reset.as_ref(),
                    &mut idle_exit,
                )
                .await
                {
                    continue 'read;
                }
                break 'read;
            }
        }
    }
    // EOF、超时和退出均不能把未提交的帧留在 stdin 上，也不能让调用方等到 wait() 之后。
    drop(control.frame);
    finish_process(
        ctx,
        state,
        control.usage.usage_tail,
        idle_exit,
        output.child_exited,
    )
    .await;
}

#[cfg(all(test, unix))]
#[path = "process_tests.rs"]
mod tests;
