use super::*;

pub(super) async fn select_route(
    origin: &str,
    session_id: &str,
    req: &SendRequest,
    has_images: bool,
    killed: &AtomicBool,
) -> Result<Option<(String, String)>, String> {
    let mut selected = None;
    if let Some(id) = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        if killed.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let resolved = crate::engine::models::dsh_selector(origin, id).await;
        if killed.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let (provider, model) = resolved?;
        let (provider, model) = (provider.trim(), model.trim());
        if provider.is_empty() || model.is_empty() {
            return Ok(None);
        }
        let mut args =
            json!({ "request": { "sessionId": session_id, "provider": provider, "model": model } });
        if let Some(effort) = req
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            args["request"]["effort"] = json!(effort);
            args["request"]["reasoningEffort"] = json!(effort);
        }
        match host_call(origin, "session/selectModel", args).await {
            Ok(receipt) => {
                // 旧宿主可能只确认操作成功。文字仍能用请求值核对快照，
                // 图片要修改供应商设置，必须得到明确的选模回执。
                selected = Some(if !has_images && receipt["selected"].is_null() {
                    (provider.to_owned(), model.to_owned())
                } else {
                    dsh_images::confirmed_route(&receipt["selected"])?
                });
            }
            Err(error) if has_images => return Err(error),
            Err(error) => {
                return Err(format!(
                    "模型切换失败，已停止发送。请确认模型后重新发送：{error}"
                ))
            }
        }
    }

    Ok(selected)
}

pub(super) async fn confirm_route(
    origin: &str,
    opened: &transport::StreamsOpened,
    selected: Option<(String, String)>,
    has_images: bool,
    killed: &AtomicBool,
) -> Result<(), String> {
    // 其他客户端可能在选模之后改变同一会话。文字和图片都不能发到已知冲突的路由。
    if let (Some(route), Some(next)) = (
        &selected,
        opened.next_model.as_ref().filter(|v| !v.is_null()),
    ) {
        if &dsh_images::confirmed_route(next)? != route {
            return Err("会话模型已变化，请重新选择模型后再发送".into());
        }
    }
    if has_images {
        let (provider, model) = match selected {
            Some(route) => route,
            None => dsh_images::current_selection(origin, opened.next_model.as_ref()).await?,
        };
        if killed.load(Ordering::SeqCst) {
            return Ok(());
        }
        dsh_images::ensure_image_admission(origin, &provider, &model, killed).await?;
    }

    Ok(())
}

pub(super) async fn send_prompt(
    ws: &mut Ws,
    origin: &str,
    session_id: &str,
    req: &SendRequest,
    prompt_images: &[dsh_images::DshPromptImage],
    killed: &AtomicBool,
) -> Result<bool, String> {
    let mut prompt_request = json!({
        "requestId": format!("codemoss-{}", uuid::Uuid::new_v4()),
        "sessionId": session_id,
        "mode": "queue",
        "content": dsh_images::build_prompt_content(&req.prompt, prompt_images),
        "clientTimeZone": client_time_zone(),
    });
    if let Some(effort) = req
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        prompt_request["effort"] = json!(effort);
        prompt_request["reasoningEffort"] = json!(effort);
    }
    // Stopped during the follow / plan waits above: a prompt sent now would
    // queue behind the next send's turn and its cancel would abort that one.
    if killed.load(Ordering::SeqCst) {
        let _ = ws.close(None).await;
        return Ok(false);
    }
    let prompt = crate::dsh_host::host_call_rpc(
        origin,
        "session/prompt",
        json!({ "request": prompt_request }),
    )
    .await;
    if let Err(error) = prompt {
        let _ = ws.close(None).await;
        return Err(format!(
            "任务下发失败：{}",
            dsh_images::format_prompt_refusal(&error)
        ));
    }

    Ok(true)
}
