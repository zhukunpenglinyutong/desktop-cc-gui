use super::*;

pub(super) async fn finish_process(
    ctx: RunContext,
    mut state: TurnState,
    mut usage_tail: Option<codex_usage::UsageTail>,
    idle_exit: Option<tokio::sync::watch::Sender<()>>,
) {
    // Last look at the session log: the final response's record may have
    // landed after the last poll tick.
    if let Some(tail) = usage_tail.as_mut() {
        for usage in tail.poll() {
            ctx.dispatch_event(&mut state, EngineEvent::Usage(usage));
        }
    }

    // Wait for exit
    let status = {
        let mut guard = ctx.child.lock().await;
        guard.wait().await.ok()
    };
    // Unix mirror of the Windows kill-on-close job guard: grandchildren the
    // CLI orphaned (background shells that outlived the turn) are still in
    // the run's process group — sweep them so a settled turn leaks nothing.
    // Clean exit → empty group → ESRCH no-op; a pid-reuse hit would need a
    // fresh process to take the just-reaped pid AND lead a new group within
    // microseconds. pid 0 is never signalled: kill(0, …) targets OUR group.
    #[cfg(unix)]
    if ctx.pid != 0 {
        kill_process_group(ctx.pid);
    }
    // The parked turn already emitted Done and released its active registry
    // entries. Drop cleans staged files and the idle entry without emitting events.
    if idle_exit.is_some() {
        drop(ctx);
        return;
    }

    retire_run(&ctx, &mut state);
    report_exit(&ctx, &mut state, status);
    if status.is_some() {
        state.confirm_exit(&ctx.core);
    }
    ctx.core.sink.flush();
    drop(ctx);
    drop(idle_exit);
}

fn retire_run(ctx: &RunContext, state: &mut TurnState) {
    for path in &ctx.cleanup_files {
        let _ = std::fs::remove_file(path);
    }
    ctx.core.registry.clear_awaiting_followup(&ctx.core.run_id);
    if state.awaiting_followup {
        crate::mcp::mark_run_ended(&ctx.core.run_id);
    }
    // The provider-model sidecar belongs to this run only.
    let _ = std::fs::remove_file(crate::engine::pi_family::served_models_path(
        &ctx.core.run_id,
    ));
    // rekey 保留运行编号。会话别名可能已指向新进程，绝不能通过它清理审批。
    if ctx
        .core
        .registry
        .get(&ctx.core.run_id)
        .is_some_and(|entry| entry.pid == ctx.pid && entry.run_id == ctx.core.run_id)
    {
        for request_id in ctx.core.registry.take_questions(&ctx.core.run_id) {
            ctx.dispatch_event(state, EngineEvent::QuestionSettled { request_id });
        }
        expire_parked_plans(&ctx.core, state, &ctx.core.run_id);
    }
    // Drain this run's registry entries: under the native session id after
    // rekey, and under the run id when the session id never arrived.
    if let Some(key) = state.native_session_id.clone() {
        ctx.core.registry.remove_if_pid(&key, ctx.pid);
    }
    ctx.core.registry.remove_if_pid(&ctx.core.run_id, ctx.pid);
    // Also clean up the preassigned session id alias if one was registered
    // at spawn (grok/codex resume): a resumed session was keyed under
    // ctx.preassigned_session_id, so we must remove that alias even if the
    // native id differs or never arrived.
    if let Some(key) = ctx.preassigned_session_id.as_deref() {
        ctx.core.registry.remove_if_pid(key, ctx.pid);
    }
}

fn report_exit(ctx: &RunContext, state: &mut TurnState, status: Option<std::process::ExitStatus>) {
    // omp writes some failures (upstream 403/5xx, quota exhaustion) to
    // stderr and then exits — sometimes cleanly, after a normal turn_end.
    // A non-empty stderr on a failed exit must reach the user even when a
    // done/error event already settled the turn; dropping it hides exactly
    // the errors the user cannot otherwise see.
    let stderr_tail = ctx
        .stderr_buf
        .lock()
        .map(|g| redact_secrets(g.trim()))
        .unwrap_or_default();
    let failed = status.map(|s| !s.success()).unwrap_or(true);
    if failed && !state.saw_error && !stderr_tail.is_empty() {
        state.push(
            &ctx.core.sink,
            &ctx.core.run_id,
            &ctx.core.engine_id,
            "warn",
            Value::String(format!("engine stderr: {stderr_tail}")),
        );
    }

    if !state.saw_done && !state.saw_error && !state.awaiting_followup {
        let killed = ctx.killed.load(std::sync::atomic::Ordering::SeqCst);
        if killed {
            // User-initiated stop: commit whatever streamed so far as a
            // normal turn end — a SIGKILL'd child is not a failure.
            state.push(
                &ctx.core.sink,
                &ctx.core.run_id,
                &ctx.core.engine_id,
                "done",
                serde_json::json!({ "usage": null }),
            );
        } else if failed || !state.saw_any_output || state.attempt_error.is_some() {
            let mut message = state.attempt_error.take().unwrap_or_else(|| {
                format!(
                    "{} exited with status {}",
                    ctx.core.engine_id,
                    status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "unknown".to_string())
                )
            });
            if !stderr_tail.is_empty() {
                message.push_str(&format!(": {stderr_tail}"));
            } else {
                // Startup failures of old/odd CLIs often land on stdout as
                // plain text instead of stderr; without this fallback the
                // banner is a bare exit code.
                let stdout_tail = ctx
                    .stdout_plain_buf
                    .lock()
                    .map(|g| redact_secrets(g.trim()))
                    .unwrap_or_default();
                if !stdout_tail.is_empty() {
                    message.push_str(&format!(": {stdout_tail}"));
                }
            }
            state.push(
                &ctx.core.sink,
                &ctx.core.run_id,
                &ctx.core.engine_id,
                "error",
                Value::String(message),
            );
        } else {
            // Clean EOF without an explicit done line (kimi).
            state.push(
                &ctx.core.sink,
                &ctx.core.run_id,
                &ctx.core.engine_id,
                "done",
                serde_json::json!({ "usage": null }),
            );
        }
    }
}
