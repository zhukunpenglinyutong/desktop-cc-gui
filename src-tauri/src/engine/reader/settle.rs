use super::*;

pub(super) async fn finish_process(
    mut ctx: RunContext,
    mut state: TurnState,
    mut usage_tail: Option<codex_usage::UsageTail>,
    idle_exit: Option<tokio::sync::watch::Sender<()>>,
    exit_seen: bool,
) {
    // Last look at the session log: the final response's record may have
    // landed after the last poll tick.
    if let Some(tail) = usage_tail.as_mut() {
        for usage in tail.poll() {
            ctx.dispatch_event(&mut state, EngineEvent::Usage(usage));
        }
    }

    // stdout 提前关闭后不再轮询预测计时器；不能带着打开的 stdin 等待 CLI 退出。
    if state.prompt_suggestion_deadline.is_some() && !exit_seen {
        ctx.core.expire_prompt_suggestion(&mut state);
    }
    // Wait for exit
    let status = {
        let mut guard = ctx.child.lock().await;
        guard.wait().await.ok()
    };
    // EOF may win the select before the child watcher announces exit.
    if !exit_seen {
        sweep_after_exit(&mut ctx);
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

/// Called once on direct child exit. Stop only descendants of this run,
/// leaving the pipe open to drain all bytes the CLI has already written.
/// A dead Windows PID is no longer a safe target for taskkill.
pub(super) fn sweep_after_exit(ctx: &mut RunContext) {
    #[cfg(unix)]
    if ctx.pid != 0 {
        kill_process_group(ctx.pid);
    }
    #[cfg(windows)]
    drop(ctx._tree_guard.take());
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
    // Snapshot the exact owner before notifying observers. A resumed run
    // may already hold the original session id while these notices flush.
    settle_pending_cards(&ctx.core, state, ctx.pid);
    ctx.core
        .registry
        .remove_run_if_pid(&ctx.core.run_id, ctx.pid);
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
    let killed = ctx.killed.load(std::sync::atomic::Ordering::SeqCst);
    let failed = status.map(|s| !s.success()).unwrap_or(true);
    let post_done_cleanup_kill = state.saw_done
        && (state.prompt_suggestion_expired || (killed && ctx.core.prompt_suggestions));
    if failed && !state.saw_error && !post_done_cleanup_kill && !stderr_tail.is_empty() {
        state.push(
            &ctx.core.sink,
            &ctx.core.run_id,
            &ctx.core.engine_id,
            "warn",
            Value::String(format!("engine stderr: {stderr_tail}")),
        );
    }

    if !state.saw_done && !state.saw_error && !state.awaiting_followup {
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
