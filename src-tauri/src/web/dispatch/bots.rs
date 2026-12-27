use super::Route::Bots;
use super::*;

/// 记忆写入失败保持结构化：错误以 JSON 字符串过桥，前端 memoryErrorMessage
/// 按 code/kind 本地化。
fn memory_ser<T: serde::Serialize>(
    r: Result<T, crate::memory::MemoryError>,
) -> Result<Value, String> {
    match r {
        Ok(value) => serde_json::to_value(value).map_err(|e| e.to_string()),
        Err(error) => Err(serde_json::to_string(&error).unwrap_or_else(|_| error.message)),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BotCreateArgs {
    input: crate::bots::BotCreate,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BotUpdateArgs {
    id: String,
    patch: crate::bots::BotPatch,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryListArgs {
    bot_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryAddArgs {
    bot_id: Option<String>,
    target: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryUpdateArgs {
    id: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryClearArgs {
    bot_id: Option<String>,
    target: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryReviewArgs {
    bot_id: String,
    engine: String,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    transcript: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    BotList,
    BotCreate,
    BotUpdate,
    BotDelete,
    BotDuplicate,
    MemoryList,
    MemoryAdd,
    MemoryUpdate,
    MemoryRemove,
    MemoryClear,
    MemoryPendingApprove,
    MemoryPendingReject,
    MemoryReview,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("bot_list", Bots(Action::BotList)),
    ("bot_create", Bots(Action::BotCreate)),
    ("bot_update", Bots(Action::BotUpdate)),
    ("bot_delete", Bots(Action::BotDelete)),
    ("bot_duplicate", Bots(Action::BotDuplicate)),
    ("memory_list", Bots(Action::MemoryList)),
    ("memory_add", Bots(Action::MemoryAdd)),
    ("memory_update", Bots(Action::MemoryUpdate)),
    ("memory_remove", Bots(Action::MemoryRemove)),
    ("memory_clear", Bots(Action::MemoryClear)),
    ("memory_pending_approve", Bots(Action::MemoryPendingApprove)),
    ("memory_pending_reject", Bots(Action::MemoryPendingReject)),
    ("memory_review", Bots(Action::MemoryReview)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // bots & prompts (composer `#`/`!` pickers)
        Action::BotList => ser(crate::bots::bot_list().await),
        Action::BotCreate => {
            let a: BotCreateArgs = parse_args(&raw)?;
            ser(crate::bots::bot_create(a.input).await)
        }
        Action::BotUpdate => {
            let a: BotUpdateArgs = parse_args(&raw)?;
            ser(crate::bots::bot_update(a.id, a.patch).await)
        }
        Action::BotDelete => {
            let a: IdArgs = parse_args(&raw)?;
            ser(crate::bots::bot_delete(app.state(), a.id).await)
        }
        Action::BotDuplicate => {
            let a: IdArgs = parse_args(&raw)?;
            ser(crate::bots::bot_duplicate(a.id).await)
        }
        // 记忆（memory/mcp.rs）：写入错误保持结构化（JSON 字符串过桥），
        // 远程界面才能和桌面一致地本地化「超限 / 安全扫描」。
        Action::MemoryList => {
            let a: MemoryListArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_list(app.state(), a.bot_id).await)
        }
        Action::MemoryAdd => {
            let a: MemoryAddArgs = parse_args(&raw)?;
            memory_ser(
                crate::memory::commands::memory_add(app.state(), a.bot_id, a.target, a.content)
                    .await,
            )
        }
        Action::MemoryUpdate => {
            let a: MemoryUpdateArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_update(app.state(), a.id, a.content).await)
        }
        Action::MemoryRemove => {
            let a: IdArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_remove(app.state(), a.id).await)
        }
        Action::MemoryClear => {
            let a: MemoryClearArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_clear(app.state(), a.bot_id, a.target).await)
        }
        Action::MemoryPendingApprove => {
            let a: IdArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_pending_approve(app.state(), a.id).await)
        }
        Action::MemoryPendingReject => {
            let a: IdArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_pending_reject(app.state(), a.id).await)
        }
        Action::MemoryReview => {
            let a: MemoryReviewArgs = parse_args(&raw)?;
            let state = app.state();
            let outcome = crate::memory::review::review(
                &state,
                &a.bot_id,
                &a.engine,
                a.provider_id.as_deref(),
                a.model.as_deref(),
                &a.transcript,
            )
            .await;
            serde_json::to_value(outcome).map_err(|e| e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn memory_error_preserves_structured_fields_over_the_string_bridge() {
        let mut error = crate::memory::MemoryError::new("LIMIT", "too long");
        error.used = Some(12);
        error.limit = Some(10);
        let raw = memory_ser::<()>(Err(error)).unwrap_err();
        assert_eq!(
            serde_json::from_str::<Value>(&raw).unwrap(),
            serde_json::json!({"code":"LIMIT","message":"too long","used":12,"limit":10})
        );
    }
}
