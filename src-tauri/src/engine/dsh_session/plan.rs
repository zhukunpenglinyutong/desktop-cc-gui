use super::*;

pub(super) async fn prepare_plan(
    core: &TurnCore,
    state: &mut TurnState,
    plan_mode: bool,
    plan_active: bool,
    origin: &str,
    session_id: &str,
    ws: &mut Ws,
) -> Result<(), String> {
    if plan_mode {
        // 进入 plan 模式：commands/execute "/plan"，并等 follow 流回读
        // plan/mode{active:true} 提交后才允许下发 prompt（事件回读确认）。
        enter_plan_mode(origin, session_id, ws, plan_active).await?;
    } else if plan_active {
        // 续聊恢复的是整段会话日志，plan 状态也随之回来（如上轮停在计划审批
        // 就被中止）。本轮不是 plan 权限，就不能继续按计划模式回复。
        if let Err(error) = leave_plan_mode(origin, session_id).await {
            core.dispatch_event(
                state,
                EngineEvent::Warn(format!(
                    "未能退出上一轮遗留的计划模式，本轮可能仍按计划模式回复：{error}"
                )),
            );
        }
    }

    Ok(())
}

/// 前置探测（PRD §5-DSH.1/2）：commands/list 确认 plan 命令存在。缺插件
/// （列表无 plan）或探测失败都受控报错，不降级 auto。
pub(super) async fn ensure_plan_command(origin: &str, session_id: &str) -> Result<(), String> {
    let listed = host_call(origin, "commands/list", json!({ "agentId": session_id }))
        .await
        .map_err(|error| format!("无法确认 host 的 plan 命令（commands/list 失败）：{error}"))?;
    if !plan_command_listed(&listed) {
        return Err(
            "当前 dsh host 未组合 plan-mode 插件（commands/list 无 plan 命令），无法进入计划审批模式；不会降级为 auto 执行"
                .to_string(),
        );
    }
    Ok(())
}

/// commands/list 应答里的 plan 命令存在性（纯函数，便于单测）。
pub(super) fn plan_command_listed(listed: &Value) -> bool {
    listed
        .as_array()
        .map(|commands| {
            commands
                .iter()
                .any(|command| command.get("name").and_then(Value::as_str) == Some("plan"))
        })
        .unwrap_or(false)
}

/// commands/execute 的应答分类（纯函数，便于单测）：未知命令返回
/// undefined（线上为 null/缺 commandId）——HTTP 200 不算成功；handler 级
/// 错误（result.kind=="error"）同样受控拒绝。
pub(super) fn plan_execute_outcome(result: &Value) -> Result<(), String> {
    if result.get("commandId").and_then(Value::as_str).is_none() {
        return Err(
            "host 未确认 /plan 命令（应答为 undefined）：plan-mode 插件可能未组合，无法进入计划审批模式"
                .to_string(),
        );
    }
    if result.pointer("/result/kind").and_then(Value::as_str) == Some("error") {
        let text = result
            .pointer("/result/text")
            .and_then(Value::as_str)
            .unwrap_or("");
        return Err(format!("/plan 命令执行失败：{text}"));
    }
    Ok(())
}

/// plan 权限的进入序列（PRD §5-DSH.2，P0 取证 DSH 节）：commands/execute
/// {agentId, line:"/plan", submittedAttachments:[]}，然后等 follow 流回读
/// plan/mode{active:true} 才返回。任何一步失败都受控报错，不降级 auto。
async fn enter_plan_mode(
    origin: &str,
    session_id: &str,
    ws: &mut Ws,
    already_active: bool,
) -> Result<(), String> {
    let result = host_call(
        origin,
        "commands/execute",
        json!({
            "agentId": session_id,
            "line": "/plan",
            "submittedAttachments": [],
        }),
    )
    .await
    .map_err(|error| format!("进入 plan 模式失败（commands/execute /plan）：{error}"))?;
    plan_execute_outcome(&result)?;
    if already_active {
        // 快照投影已显示 plan.active：本次 /plan 是 noop，不会再追加
        // plan/mode 事件，无需等待回读。
        return Ok(());
    }
    await_plan_mode_active(ws).await
}

/// 退出续聊带回来的 plan 状态：`/plan off` 在无 open turn 时立即 committed，
/// 有 open turn 时排到下一个 pre-step，两者都早于本轮 prompt 的第一步，
/// 所以不必像进入那样等回读。
async fn leave_plan_mode(origin: &str, session_id: &str) -> Result<(), String> {
    let result = host_call(
        origin,
        "commands/execute",
        json!({
            "agentId": session_id,
            "line": "/plan off",
            "submittedAttachments": [],
        }),
    )
    .await?;
    plan_off_outcome(&result)
}

/// `/plan off` 的应答：只有 `result.kind == "success"` 算退出成功（含
/// "已是非计划模式" 的 noop）；undefined 应答或 error 结果都如实上报。
pub(super) fn plan_off_outcome(result: &Value) -> Result<(), String> {
    if result.pointer("/result/kind").and_then(Value::as_str) == Some("success") {
        return Ok(());
    }
    Err(result
        .pointer("/result/text")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .unwrap_or("host 未确认 /plan off")
        .to_string())
}

/// 等 follow 流回读 plan/mode{active:true}（P0：无 open turn 时 /plan 立即
/// committed 并向会话日志追加该事件，随 follow 流下行）。超时/断流 =
/// host 未确认，受控报错；期间到达的其它事件（含 plan/mode:false）按
/// 正常事件忽略。
async fn await_plan_mode_active(ws: &mut Ws) -> Result<(), String> {
    let started = tokio::time::Instant::now();
    while started.elapsed() < PLAN_MODE_CONFIRM_TIMEOUT {
        let remaining = PLAN_MODE_CONFIRM_TIMEOUT.saturating_sub(started.elapsed());
        match tokio::time::timeout(remaining, ws.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                    continue;
                };
                if value.get("type").and_then(Value::as_str) != Some("item")
                    || value.get("streamId").and_then(Value::as_str) != Some(STREAM_FOLLOW)
                {
                    continue;
                }
                if value.pointer("/value/event/type").and_then(Value::as_str) == Some("plan/mode")
                    && value
                        .pointer("/value/event/data/active")
                        .and_then(Value::as_bool)
                        == Some(true)
                {
                    return Ok(());
                }
            }
            Ok(Some(Ok(_))) => {} // ping/pong/binary: keep waiting
            _ => break,
        }
    }
    Err(
        "等待 plan/mode active 确认超时：host 未确认进入 plan 模式，已中止发送（不降级 auto）"
            .to_string(),
    )
}
