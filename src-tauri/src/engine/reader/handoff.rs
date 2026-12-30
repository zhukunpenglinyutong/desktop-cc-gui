use super::*;

pub(super) type ParkedCodeBuddy = (
    crate::engine::registry::ChildEntry,
    tokio::sync::oneshot::Receiver<crate::engine::codebuddy::ResumeTurn>,
    tokio::sync::watch::Sender<()>,
);

pub(super) fn park_codebuddy(
    ctx: &RunContext,
    session_id: &str,
    signature: [u8; 32],
) -> Option<ParkedCodeBuddy> {
    let registry = &ctx.core.registry;
    let mut runs = registry.0.lock().ok()?;
    let entry = runs.get(&ctx.core.run_id)?.clone();
    if entry.killed.load(std::sync::atomic::Ordering::SeqCst)
        || !entry.questions.lock().ok()?.is_empty()
        || !entry.plans.lock().ok()?.is_empty()
        || runs
            .get(session_id)
            .is_some_and(|run| run.run_id != entry.run_id)
    {
        return None;
    }
    let mut idle = registry.4.lock().ok()?;
    if idle.contains_key(session_id) {
        return None;
    }
    let (resume, next) = tokio::sync::oneshot::channel();
    let (exited, exit) = tokio::sync::watch::channel(());
    crate::engine::codebuddy::make_room_for_idle(&mut idle);
    idle.insert(
        session_id.to_string(),
        crate::engine::codebuddy::IdleProcess {
            entry: entry.clone(),
            signature,
            resume: Some(resume),
            exited: exit,
            parked_at: std::time::Instant::now(),
        },
    );
    runs.retain(|_, run| run.run_id != entry.run_id);
    Some((entry, next, exited))
}

/// None means no bytes were written and a fresh process may safely retry.
pub(super) async fn write_codebuddy_prompt(
    entry: &crate::engine::registry::ChildEntry,
    payload: String,
) -> Option<bool> {
    let mut guard = entry.stdin.as_ref()?.lock().await;
    let stdin = guard.as_mut()?;
    let mut frame = payload.into_bytes();
    frame.push(b'\n');
    let deadline = tokio::time::Instant::now() + READER_SETTLE_GRACE;
    let written = tokio::time::timeout_at(deadline, stdin.write(&frame))
        .await
        .ok()?
        .ok()?;
    if written == 0 {
        return None;
    }
    Some(matches!(
        tokio::time::timeout_at(deadline, stdin.write_all(&frame[written..])).await,
        Ok(Ok(()))
    ))
}

pub(super) fn frame_live(
    ctx: &RunContext,
    request: &crate::engine::registry::FollowupRequest,
) -> bool {
    !request.reply.is_closed()
        && ctx
            .core
            .registry
            .get(&request.run_id)
            .is_some_and(|next| !next.killed.load(std::sync::atomic::Ordering::SeqCst))
}

// 开始写之前仍能无损取消并恢复登记。写入半帧后则只能关闭旧进程。
pub(super) fn begin_claude_frame(
    ctx: &RunContext,
    state: &mut TurnState,
    request: crate::engine::registry::FollowupRequest,
) -> Option<crate::engine::registry::FollowupRequest> {
    if frame_live(ctx, &request) {
        return Some(request);
    }
    ctx.core.park_input(state);
    let _ = request.reply.send(Err("CCGUI_FOLLOWUP_CHANGED".into()));
    None
}

// 可先写入完整的预测控制帧。用户正文仍只有一行，切换编号后才提交它的换行。
pub(in crate::engine) async fn stage_claude_frame(
    mut request: crate::engine::registry::FollowupRequest,
) -> crate::engine::registry::FollowupRequest {
    if let (Some(mut guard), Some(payload)) = (request.stdin.take(), request.payload.take()) {
        let ok = if let Some(stdin) = guard.as_mut() {
            matches!(
                tokio::time::timeout(READER_SETTLE_GRACE, stdin.write_all(payload.as_bytes()))
                    .await,
                Ok(Ok(()))
            )
        } else {
            false
        };
        if ok {
            request.stdin = Some(guard);
        } else {
            // 超时或出错时管道可能已残留半帧，必须关闭写端，禁止后续控制回复拼接。
            *guard = None;
        }
    } else {
        request.stdin = None;
    }
    request
}

pub(super) async fn finish_frame(
    request: &mut crate::engine::registry::FollowupRequest,
    registry: &ProcessRegistry,
) -> bool {
    let Some(mut guard) = request.stdin.take() else {
        return false;
    };
    let Some(writer) = guard.as_mut() else {
        return false;
    };
    let result = tokio::time::timeout(READER_SETTLE_GRACE, async {
        writer.write_all(b"\n").await?;
        request
            .committed
            .store(true, std::sync::atomic::Ordering::Release);
        // 半帧写入期间发生撤销时，紧跟提交换行发送关闭指令，不能重放已提交的正文。
        if request
            .prediction_generation
            .is_some_and(|g| g != registry.prediction_generation())
        {
            let off = crate::engine::prompt_suggestions::claude_prediction_control(false);
            writer.write_all(format!("{off}\n").as_bytes()).await?;
        }
        Ok::<_, std::io::Error>(())
    })
    .await;
    if matches!(result, Ok(Ok(()))) {
        true
    } else {
        *guard = None;
        false
    }
}

pub(in crate::engine) async fn accept_claude_turn(
    ctx: &mut RunContext,
    state: &mut TurnState,
    request: &mut crate::engine::registry::FollowupRequest,
    queued: bool,
) -> Result<bool, String> {
    use std::sync::atomic::Ordering::SeqCst;
    let registry = &ctx.core.registry;
    let session = state
        .native_session_id
        .clone()
        .ok_or("CCGUI_FOLLOWUP_CHANGED")?;
    if ctx.killed.load(SeqCst) {
        return Err("CCGUI_FOLLOWUP_CHANGED".into());
    }
    // 半帧不可撤销，取消后必须关闭管道，不能把半帧留给下一条消息。
    if request.reply.is_closed() {
        let registry = Arc::clone(registry);
        let old = ctx.core.run_id.clone();
        tokio::task::spawn_blocking(move || registry.kill(&old));
        return Err("CCGUI_FOLLOWUP_CHANGED".into());
    }
    let reuse = queued || request.stdin.is_some();
    let activated = registry.switch_claude_turn(&session, &ctx.core.run_id, &request.run_id, reuse);
    let (Ok(entry), true) = (&activated, reuse) else {
        let registry = Arc::clone(registry);
        let run = ctx.core.run_id.clone();
        tokio::task::spawn_blocking(move || registry.kill(&run))
            .await
            .map_err(|e| e.to_string())?;
        activated?;
        return Ok(false);
    };
    let pending = state.pending_background_tasks;
    crate::engine::activity::end(&ctx.core.run_id);
    crate::mcp::mark_run_ended(&ctx.core.run_id);
    // The reader owns the switch. No late send receipt can re-grant a
    // generation revoked while the previous process was receiving the frame.
    ctx.core.prompt_suggestions &= !state.prediction_init_rejected;
    registry.activate_prediction(
        &entry.run_id,
        request
            .prediction_generation
            .filter(|_| ctx.core.prompt_suggestions),
    );
    ctx.core.run_id = entry.run_id.clone();
    ctx.killed = Arc::clone(&entry.killed);
    ctx.preassigned_session_id = Some(session);
    if let Some(prefs) = &ctx.core.followup {
        crate::mcp::register_run(&ctx.core.run_id, &prefs.workspace.to_string_lossy());
    }
    *state = begin_process_turn(ctx);
    state.pending_background_tasks = pending;
    if ctx.killed.load(SeqCst) || (!queued && !finish_frame(request, registry).await) {
        ctx.dispatch_event(state, EngineEvent::Error("Claude stdin closed".into()));
    }
    Ok(true)
}
