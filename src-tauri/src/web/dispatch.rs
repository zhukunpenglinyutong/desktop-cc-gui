use serde::Deserialize;
use serde_json::Value;
use tauri::Manager;

use super::{web_access_status, web_device_revoke, web_devices};

// ==================== Command dispatch ====================

#[derive(Deserialize)]
struct DeviceIdArgs {
    id: String,
}

#[derive(Deserialize)]
struct DiagnosticsEnabledArgs {
    enabled: bool,
}

fn parse_args<T: serde::de::DeserializeOwned>(raw: &Value) -> Result<T, String> {
    serde_json::from_value(raw.clone()).map_err(|e| format!("invalid args: {e}"))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportMessage {
    #[serde(flatten)]
    message: crate::history::Message,
    #[serde(skip_serializing_if = "Option::is_none")]
    args_omitted: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    args_lang: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_omitted: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_lang: Option<&'static str>,
}

const MAX_EXPORT_TOOL_PAYLOAD_CHARS: usize = 10_000;

/// Match ECMAScript `OrdinaryOwnPropertyKeys` array-index recognition:
/// canonical decimal integer in `0..=2^32 - 2` (no leading zeros or sign).
fn js_array_index(key: &str) -> Option<u32> {
    if key.starts_with('+') || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    let index = key.parse::<u32>().ok()?;
    (index != u32::MAX).then_some(index)
}

/// Convert integral floats within JS's safe integer range (`1.0` -> `1`, `-0.0` -> `0`)
/// so host pretty-printing matches browser `JSON.stringify`.
fn js_safe_integral_float(num: &serde_json::Number) -> Option<i64> {
    if num.is_i64() || num.is_u64() {
        return None;
    }
    let f = num.as_f64()?;
    if f.is_finite()
        && f.fract() == 0.0
        && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&f)
    {
        Some(f as i64)
    } else {
        None
    }
}

/// Cheap read-only check so ordinary oversized JSON tool payloads (without
/// out-of-order array-index keys or `.0` integral floats) avoid deep-cloning
/// the `Value` tree and re-serializing a second time.
fn needs_js_json_normalization(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            let mut seen_non_index = false;
            let mut last_index: Option<u32> = None;
            for (k, v) in map {
                if let Some(idx) = js_array_index(k) {
                    if seen_non_index || last_index.is_some_and(|prev| idx < prev) {
                        return true;
                    }
                    last_index = Some(idx);
                } else {
                    seen_non_index = true;
                }
                if needs_js_json_normalization(v) {
                    return true;
                }
            }
            false
        }
        Value::Array(items) => items.iter().any(needs_js_json_normalization),
        Value::Number(num) => js_safe_integral_float(num).is_some(),
        _ => false,
    }
}

/// Normalize JSON object key ordering (array-index keys ascending first, then
/// remaining keys in original insertion order) and integral floats (`1.0` -> `1`)
/// so host-truncated Web tool payloads match browser `JSON.stringify(v, null, 2)`.
fn normalize_value_for_js_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut indexed: Vec<(u32, &String, &Value)> = Vec::new();
            let mut others: Vec<(&String, &Value)> = Vec::new();
            for (k, v) in map {
                if let Some(idx) = js_array_index(k) {
                    indexed.push((idx, k, v));
                } else {
                    others.push((k, v));
                }
            }
            indexed.sort_by_key(|(idx, _, _)| *idx);
            let mut out = serde_json::Map::with_capacity(map.len());
            for (_, k, v) in indexed {
                out.insert(k.clone(), normalize_value_for_js_json(v));
            }
            for (k, v) in others {
                out.insert(k.clone(), normalize_value_for_js_json(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(normalize_value_for_js_json).collect()),
        Value::Number(num) => match js_safe_integral_float(num) {
            Some(int) => Value::Number(int.into()),
            None => Value::Number(num.clone()),
        },
        _ => value.clone(),
    }
}

fn truncate_export_tool_field(
    slot: &mut Option<Value>,
) -> Result<(Option<usize>, Option<&'static str>), String> {
    let Some(value) = slot.as_ref() else {
        return Ok((None, None));
    };
    let formatted;
    let (text, lang) = if let Some(text) = value.as_str() {
        (text.trim(), None)
    } else {
        let initial = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
        if initial.char_indices().nth(MAX_EXPORT_TOOL_PAYLOAD_CHARS).is_none() {
            return Ok((None, None));
        }
        if needs_js_json_normalization(value) {
            // Release the first buffer before allocating the normalized Value and output.
            drop(initial);
            let normalized = normalize_value_for_js_json(value);
            formatted = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
        } else {
            formatted = initial;
        }
        (formatted.as_str(), Some("json"))
    };
    let Some((boundary, _)) = text.char_indices().nth(MAX_EXPORT_TOOL_PAYLOAD_CHARS) else {
        return Ok((None, None));
    };
    let omitted = text[boundary..].chars().count();
    *slot = Some(Value::String(text[..boundary].to_owned()));
    Ok((Some(omitted), lang))
}

// Bound tool text before it enters the relay. The client localizes the omitted count.
fn prepare_export_messages(
    messages: Vec<crate::history::Message>,
    args: &Value,
) -> Result<Vec<ExportMessage>, String> {
    let skip_tools = args["includeTools"] == false;
    let skip_thinking = args["includeThinking"] == false;
    let mut rows = Vec::with_capacity(messages.len());
    for mut message in messages {
        if (message.role == "tool" && skip_tools) || (message.role == "thinking" && skip_thinking) {
            continue;
        }
        message.images.iter_mut().for_each(String::clear);
        message.todos = None;
        message.usage = None;
        let ((args_omitted, args_lang), (result_omitted, result_lang)) = if message.role == "tool" {
            (
                truncate_export_tool_field(&mut message.args)?,
                truncate_export_tool_field(&mut message.result)?,
            )
        } else {
            ((None, None), (None, None))
        };
        rows.push(ExportMessage {
            message,
            args_omitted,
            args_lang,
            result_omitted,
            result_lang,
        });
    }
    Ok(rows)
}

async fn load_export_messages(
    app: &tauri::AppHandle,
    raw: &Value,
) -> Result<Vec<crate::history::Message>, String> {
    let a: SessionFileArgs = parse_args(raw)?;
    crate::history::reader::load_all_session_messages(
        app.state(),
        a.engine,
        a.session_id,
        a.workspace_path,
        a.remote_path,
    )
    .await
}

pub(super) fn export_payload_json(
    messages: Vec<crate::history::Message>,
    args: &Value,
) -> Result<String, String> {
    let rows = prepare_export_messages(messages, args)?;
    serde_json::to_string(&rows).map_err(|e| e.to_string())
}

pub(super) async fn dispatch_export_json(
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<String, String> {
    let messages = load_export_messages(app, &raw).await?;
    export_payload_json(messages, &raw)
}

fn export_payload(messages: Vec<crate::history::Message>, args: &Value) -> Result<Value, String> {
    let rows = prepare_export_messages(messages, args)?;
    serde_json::to_value(rows).map_err(|e| e.to_string())
}

fn ser<T: serde::Serialize>(r: Result<T, String>) -> Result<Value, String> {
    r.and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
}

/// 记忆写入失败保持结构化：错误以 JSON 字符串过桥，前端 memoryErrorMessage
/// 按 code/kind 本地化。
fn memory_ser<T: serde::Serialize>(
    r: Result<T, crate::memory::MemoryError>,
) -> Result<Value, String> {
    match r {
        Ok(value) => serde_json::to_value(value).map_err(|e| e.to_string()),
        Err(error) => Err(
            serde_json::to_string(&error).unwrap_or_else(|_| error.message),
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EngineIdArgs {
    engine: String,
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginReadFileArgs {
    id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginReadArtworkArgs {
    id: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginIdArgs {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginStorageKeyArgs {
    id: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginStorageSetArgs {
    id: String,
    key: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAssetIdArgs {
    plugin_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAssetPathArgs {
    plugin_id: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAssetRevokeArgs {
    plugin_id: String,
    grant_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpsertProviderArgs {
    engine: String,
    id: String,
    json: Value,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReorderProvidersArgs {
    engine: String,
    ids: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetEngineEnabledArgs {
    engine: String,
    enabled: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HashArgs {
    hash: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportCcSwitchFromPathArgs {
    path: String,
    engine: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchProviderModelsArgs {
    base_url: String,
    #[serde(default)]
    api_key: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSettingsArgs {
    settings: crate::settings::AppSettings,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendMessageArgs {
    run_id: Option<String>,
    engine: String,
    workspace_path: String,
    session_id: Option<String>,
    prompt: String,
    #[serde(default)]
    prompt_contributions: Vec<crate::engine::PromptContribution>,
    /// ccgui 内置 `/compact`：OMP 走原生 compact RPC 命令。默认值让旧客户端保持可用。
    #[serde(default)]
    native_compact: Option<bool>,
    image_paths: Option<Vec<String>>,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    provider_id: Option<String>,
    /// Desktop-only feature; default keeps older web clients compatible.
    #[serde(default)]
    computer_use: Option<bool>,
    /// 记忆工具挂载（memory/mcp.rs）：默认值让旧客户端保持可用。
    #[serde(default)]
    memory_bot: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionIdArgs {
    session_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrewarmOmpArgs {
    workspace_path: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    permission: Option<String>,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    memory_bot: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunIdsArgs {
    run_ids: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnswerQuestionArgs {
    session_id: String,
    request_id: String,
    /// Question text → chosen label(s); `None` is the user's skip/dismiss.
    #[serde(default)]
    answers: Option<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EngineArgs {
    engine: String,
    workspace: Option<String>,
    #[serde(default)]
    force: Option<bool>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginHostArgs {
    plugin_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginUsageQueryArgs {
    plugin_id: String,
    query: crate::usage_stats::QueryRequest,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginLimitsArgs {
    plugin_id: String,
    providers: Option<Vec<String>>,
    refresh: Option<bool>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginEngineArgs {
    plugin_id: String,
    engine: String,
    workspace: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginCatalogArgs {
    plugin_id: String,
    workspace: Option<String>,
    #[serde(default)]
    refresh_providers: Option<bool>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfficialConfigWriteArgs {
    engine: String,
    files: Vec<crate::provider_files::OfficialConfigDraft>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavePastedImageArgs {
    data_base64: String,
    extension: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathsArgs {
    paths: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadSessionPageArgs {
    engine: String,
    session_id: String,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: Option<bool>,
    #[serde(alias = "mobileHistoryRevision")]
    history_revision: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadSessionImageArgs {
    reference: String,
    full: Option<bool>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadRemoteSessionPageArgs {
    workspace_path: String,
    engine: String,
    session_id: String,
    remote_path: String,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: Option<bool>,
    #[serde(alias = "mobileHistoryRevision")]
    history_revision: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionFileArgs {
    engine: String,
    session_id: String,
    workspace_path: Option<String>,
    remote_path: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteSessionFileArgs {
    engine: String,
    session_id: String,
    content: String,
    expected_version: String,
    workspace_path: Option<String>,
    remote_path: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteRemoteSessionArgs {
    workspace_path: String,
    engine: String,
    session_id: String,
    remote_path: String,
}
/// 会话分叉：`at` 省略即 tip 分叉（完整轮次末尾）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForkSessionArgs {
    engine: String,
    session_id: String,
    at: Option<crate::engine::fork::ForkAnchor>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EngineSessionArgs {
    engine: String,
    session_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordAcceptedFrameArgs {
    engine: String,
    session_id: String,
    frame: String,
    workspace_path: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordAcceptedFramesArgs {
    engine: String,
    session_id: String,
    frames: Vec<String>,
    workspace_path: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchiveSessionArgs {
    session: crate::history::SessionMeta,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinSessionArgs {
    engine: String,
    session_id: String,
    pinned: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameSessionArgs {
    engine: String,
    session_id: String,
    title: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RememberModelArgs {
    engine: String,
    session_id: String,
    model: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RememberEffortArgs {
    engine: String,
    session_id: String,
    effort: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RememberProviderArgs {
    engine: String,
    session_id: String,
    provider_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListDirArgs {
    path: String,
    /// File tree root: opts into per-entry Git ignore flags.
    git_ignore_root: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathArgs {
    path: String,
    encoding: Option<String>,
    /// Optional workspace meta passthrough (plugin workspaces.add keeps
    /// transport descriptions alive on the web runtime too).
    meta: Option<serde_json::Value>,
    /// Optional worktree registration (host UI: 新建/恢复 worktree 子工作区).
    kind: Option<String>,
    parent_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileIndexArgs {
    path: String,
    /// Optional: include gitignored entries (chat file-link fallback).
    #[serde(default)]
    include_ignored: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAddWorkspaceArgs {
    plugin_id: String,
    path: String,
    meta: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdsArgs {
    ids: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdArgs {
    id: String,
}

#[derive(Deserialize)]
struct SetWorkspacePinnedArgs {
    id: String,
    pinned: bool,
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
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocaleArgs {
    locale: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuiltInAgentIdArgs {
    agent_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuiltInAgentEnabledArgs {
    agent_id: String,
    enabled: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuiltInAgentDivisionEnabledArgs {
    division_id: String,
    enabled: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptsCreateArgs {
    path: String,
    scope: String,
    name: String,
    description: Option<String>,
    argument_hint: Option<String>,
    content: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptPathArgs {
    path: String,
    prompt_path: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptUpdateArgs {
    path: String,
    prompt_path: String,
    updates: crate::prompts::PromptUpdates,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptMoveArgs {
    path: String,
    prompt_path: String,
    scope: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetWorkspaceGroupArgs {
    id: String,
    group_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteFileArgs {
    path: String,
    content: String,
    encoding: Option<String>,
    bom: Option<bool>,
    line_ending: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameItemArgs {
    from: String,
    to: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PasteItemArgs {
    source: String,
    target_dir: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchTextArgs {
    path: String,
    query: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchMessagesArgs {
    query: String,
    limit: Option<u32>,
    offset: Option<u32>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitDiffArgs {
    path: String,
    file: String,
    staged: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitFilesArgs {
    path: String,
    files: Vec<String>,
}
#[derive(Deserialize)]
struct GitTreeArgs {
    levels: Vec<crate::git::GitTreeLevel>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitCommitArgs {
    path: String,
    message: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitCheckoutArgs {
    path: String,
    branch: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitCreateBranchArgs {
    path: String,
    name: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenWorkspaceArgs {
    path: String,
    app: Option<String>,
    #[serde(default)]
    args: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenCustomProgramArgs {
    executable_path: String,
    path: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetProgramIconArgs {
    executable_path: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalOpenArgs {
    id: String,
    cwd: String,
    cols: u16,
    rows: u16,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalWriteArgs {
    id: String,
    data: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalResizeArgs {
    id: String,
    cols: u16,
    rows: u16,
}

/// Error prefix of commands the bridge refuses (the frontend shows them as a
/// desktop-only notice).
const DESKTOP_ONLY_PREFIX: &str = "desktop-only: ";

/// Changing how this desktop is reached (relay target, on/off, unattended
/// autostart, worker deploy) or who may reach it (device approval) needs
/// someone at the desktop. A leaked LAN token or an approved phone must not be
/// able to turn one visit into a standing backdoor. Revoking stays remote: it
/// only ever narrows access.
fn desktop_only_refusal(cmd: &str) -> Option<String> {
    matches!(
        cmd,
        "web_relay_start"
            | "web_relay_stop"
            | "web_relay_unattended"
            | "web_relay_unattended_set"
            | "relay_deploy_pack"
            | "relay_deploy"
            | "web_device_approve"
            | "prepare_pi_workspace_trust"
            | "get_pi_workspace_trust"
            | "set_pi_workspace_trust"
            | "get_omp_workspace_extensions"
            | "set_omp_workspace_extensions"
    )
    .then(|| format!("{DESKTOP_ONLY_PREFIX}{cmd} is only available on the desktop"))
}

/// Remote sends never mount the computer-use driver: screen capture and input
/// injection need someone at the machine, and the global Esc stop only arms
/// for sends made on the desktop.
fn remote_computer_use(_requested: Option<bool>) -> Option<bool> {
    None
}

/// A remote settings write keeps everything that decides who can reach the
/// desktop — and the analytics switch, which is desktop-only too — at the
/// desktop's current values. Ordinary preferences still follow the client.
fn keep_desktop_owned_settings(
    mut incoming: crate::settings::AppSettings,
    current: &crate::settings::AppSettings,
) -> crate::settings::AppSettings {
    incoming.web_auth_enabled = current.web_auth_enabled;
    incoming.web_auth_key = current.web_auth_key.clone();
    incoming.web_relay_url = current.web_relay_url.clone();
    incoming.web_relay_key = current.web_relay_key.clone();
    incoming.web_relay_unattended = current.web_relay_unattended;
    incoming.web_access_auto_start = current.web_access_auto_start;
    incoming.web_access_port = current.web_access_port;
    incoming.web_access_token = current.web_access_token.clone();
    incoming.analytics_enabled = current.analytics_enabled;
    crate::settings::discard_legacy_extension_settings(&mut incoming);
    incoming
}

/// Routes a bridge invoke to the same command functions the Tauri handler
/// uses. Sync commands run inline: the heaviest (git diff, config writes) are
/// milliseconds-scale, and the per-invoke tokio task keeps the read loop
/// unblocked. Commands that genuinely need a thread pool already
/// spawn_blocking internally (git_status, read_file, search_text…).
pub(super) async fn dispatch(
    app: &tauri::AppHandle,
    cmd: &str,
    raw: Value,
) -> Result<Value, String> {
    if let Some(refusal) = desktop_only_refusal(cmd) {
        return Err(refusal);
    }
    match cmd {
        // config
        "get_cli_config" => ser(crate::config::get_cli_config()),
        "upsert_provider" => {
            let a: UpsertProviderArgs = parse_args(&raw)?;
            ser(crate::config::upsert_provider(
                app.state(),
                a.engine,
                a.id,
                a.json,
            ))
        }
        "delete_provider" => {
            let a: EngineIdArgs = parse_args(&raw)?;
            ser(crate::config::delete_provider(app.state(), a.engine, a.id))
        }
        "set_current_provider" => {
            let a: EngineIdArgs = parse_args(&raw)?;
            ser(crate::config::set_current_provider(
                app.state(),
                a.engine,
                a.id,
            ))
        }
        "provider_file_paths" => {
            let a: EngineArgs = parse_args(&raw)?;
            ser(Ok::<_, String>(crate::provider_files::provider_file_paths(
                a.engine,
            )))
        }
        "official_config_read" => {
            let a: EngineArgs = parse_args(&raw)?;
            ser(crate::provider_files::official_config_read(a.engine))
        }
        "official_config_write" => {
            let a: OfficialConfigWriteArgs = parse_args(&raw)?;
            ser(crate::provider_files::official_config_write(
                app.state(),
                a.engine,
                a.files,
            ))
        }
        "reorder_providers" => {
            let a: ReorderProvidersArgs = parse_args(&raw)?;
            ser(crate::config::reorder_providers(
                app.state(),
                a.engine,
                a.ids,
            ))
        }
        "set_engine_enabled" => {
            let a: SetEngineEnabledArgs = parse_args(&raw)?;
            ser(crate::config::set_engine_enabled(
                app.state(),
                a.engine,
                a.enabled,
            ))
        }
        // cc-switch interop
        "check_cc_switch" => ser(crate::cc_switch::check_cc_switch().await),
        "dismiss_cc_switch" => {
            let a: HashArgs = parse_args(&raw)?;
            ser(crate::cc_switch::dismiss_cc_switch(a.hash))
        }
        "import_cc_switch" => {
            let a: EngineArgs = parse_args(&raw)?;
            ser(crate::cc_switch::import_cc_switch(app.state(), a.engine))
        }
        "import_cc_switch_from_path" => {
            let a: ImportCcSwitchFromPathArgs = parse_args(&raw)?;
            ser(crate::cc_switch::import_cc_switch_from_path(
                app.state(),
                a.path,
                a.engine,
            ))
        }
        "fetch_provider_models" => {
            let a: FetchProviderModelsArgs = parse_args(&raw)?;
            ser(crate::provider_models::fetch_provider_models(a.base_url, a.api_key).await)
        }
        // settings
        "get_app_settings" => ser(crate::settings::get_app_settings()),
        "set_workspace_default_engine" => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                workspace_id: String,
                engine: String,
            }
            let a: Args = parse_args(&raw)?;
            ser(crate::settings::set_workspace_default_engine(app.clone(), a.workspace_id, a.engine))
        }
        "update_app_settings" => {
            let a: UpdateSettingsArgs = parse_args(&raw)?;
            ser(crate::settings::update_app_settings_merged(
                app.clone(),
                a.settings,
                Some(keep_desktop_owned_settings),
            ))
        }
        // engine
        "send_message" => {
            let a: SendMessageArgs = parse_args(&raw)?;
            ser(crate::engine::send_message(
                app.state(),
                a.engine,
                a.workspace_path,
                a.session_id,
                a.prompt,
                a.prompt_contributions,
                a.native_compact,
                a.image_paths,
                a.model,
                a.effort,
                a.permission,
                a.provider_id,
                a.run_id,
                remote_computer_use(a.computer_use),
                a.memory_bot,
            )
            .await)
        }
        "close_idle_codebuddy" => {
            let a: SessionIdArgs = parse_args(&raw)?;
            ser(crate::engine::close_idle_codebuddy(app.state(), a.session_id).await)
        }
        "prewarm_omp_session" => {
            let a: PrewarmOmpArgs = parse_args(&raw)?;
            ser(crate::engine::prewarm_omp_session(
                app.state(),
                a.workspace_path,
                a.session_id,
                a.model,
                a.effort,
                a.permission,
                a.provider_id,
                a.memory_bot,
            )
            .await)
        }
        "close_omp_session" => {
            let a: SessionIdArgs = parse_args(&raw)?;
            ser(crate::engine::close_omp_session(app.state(), a.session_id).await)
        }
        "interrupt_session" => {
            let a: SessionIdArgs = parse_args(&raw)?;
            ser(crate::engine::interrupt_session(app.clone(), app.state(), a.session_id).await)
        }
        // The remote UI runs the same orphan sweep over the runs it observes;
        // without this case every silent run there would stay "running".
        "live_runs" => {
            let a: RunIdsArgs = parse_args(&raw)?;
            ser(crate::engine::live_runs(app.state(), a.run_ids).await)
        }
        // Run-status panel: read-only facts about runs the client already
        // observes (timestamps, tool names, retry reasons), same as desktop.
        "run_activity" => {
            let a: RunIdsArgs = parse_args(&raw)?;
            ser(crate::engine::run_activity(a.run_ids).await)
        }
        // The remote UI renders the same AskUserQuestion card as the desktop
        // (events already reach it); without this case its 提交/忽略 buttons
        // failed with `unknown command: answer_question`.
        "answer_question" => {
            let a: AnswerQuestionArgs = parse_args(&raw)?;
            ser(
                crate::engine::answer_question(app.state(), a.session_id, a.request_id, a.answers)
                    .await,
            )
        }
        "list_engines" => ser(crate::engine::list_engines().await),
        "list_engine_models" => {
            let a: EngineArgs = parse_args(&raw)?;
            ser(
                crate::engine::models::list_engine_models(app.state(), a.engine, a.workspace, a.force)
                    .await,
            )
        }
        // Plugin model discovery is safe for remote hosts: the desktop that
        // owns the engines performs the authoritative probes and re-checks
        // host:models. Window control remains desktop-Tauri only.
        "plugin_list_engines" => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_host::plugin_list_engines(a.plugin_id).await)
        }
        "plugin_list_engine_models" => {
            let a: PluginEngineArgs = parse_args(&raw)?;
            ser(crate::plugin_host::plugin_list_engine_models(
                app.state(),
                a.plugin_id,
                a.engine,
                a.workspace,
            )
            .await)
        }
        "plugin_model_catalog" => {
            let a: PluginCatalogArgs = parse_args(&raw)?;
            ser(crate::plugin_host::plugin_model_catalog(
                app.state(),
                a.plugin_id,
                a.workspace,
                a.refresh_providers,
            )
            .await)
        }
        // Usage statistics & subscription limits: read-only data the desktop
        // computes; the remote client renders the same plugin, and every
        // call re-checks usage.read / limits.read in plugin_usage.
        "plugin_usage_query" => {
            let a: PluginUsageQueryArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_query(app.clone(), a.plugin_id, a.query).await)
        }
        "plugin_usage_sources" => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_sources(app.clone(), a.plugin_id).await)
        }
        "plugin_usage_refresh" => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_refresh(app.clone(), a.plugin_id).await)
        }
        "plugin_usage_rescan" => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_rescan(app.clone(), a.plugin_id).await)
        }
        "plugin_usage_prices" => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_prices(app.clone(), a.plugin_id).await)
        }
        "plugin_usage_update_prices" => {
            let a: PluginHostArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_usage_update_prices(app.clone(), a.plugin_id).await)
        }
        "plugin_limits_get" => {
            let a: PluginLimitsArgs = parse_args(&raw)?;
            ser(crate::plugin_usage::plugin_limits_get(a.plugin_id, a.providers, a.refresh).await)
        }
        // NB: cli_credential_consent_* / cli_credential_sources are
        // intentionally absent — only the desktop user may allow reading
        // local CLI logins (src-tauri/src/usage_limits/consent.rs).
        "save_pasted_image" => {
            let a: SavePastedImageArgs = parse_args(&raw)?;
            ser(crate::engine::images::save_pasted_image(
                a.data_base64,
                a.extension,
            ))
        }
        "import_attachments" => {
            let a: PathsArgs = parse_args(&raw)?;
            ser(crate::engine::images::import_attachments(a.paths))
        }
        // The web bridge has no OS pasteboard to read (and browsers expose no
        // file path to page JavaScript): pasted files stay limited to the
        // flavors the paste event itself carried.
        "clipboard_file_snapshot" => ser(Ok::<crate::clipboard::ClipboardFileSnapshot, String>(
            crate::clipboard::ClipboardFileSnapshot {
                paths: Vec::new(),
                change_count: None,
            },
        )),
        // No generation either: the tree then always pastes its own item.
        "clipboard_change_count" => ser(Ok::<Option<u64>, String>(None)),
        // Same reason: nothing to write. The tab keeps the in-app tree
        // clipboard, so Copy/Paste inside the tree still works.
        "clipboard_set_file_paths" => ser(Ok::<(), String>(())),
        // history
        "list_sessions" => ser(crate::history::reader::list_sessions(app.state()).await),
        "list_archived_sessions" => {
            ser(crate::history::reader::list_archived_sessions(app.state()).await)
        }
        "archive_session" => {
            let a: ArchiveSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::archive_session(
                app.state(),
                a.session,
            )
            .await)
        }
        "restore_session" => {
            let a: EngineSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::restore_session(
                app.state(),
                a.engine,
                a.session_id,
            )
            .await)
        }
        "load_session_page" => {
            let a: LoadSessionPageArgs = parse_args(&raw)?;
            let page = crate::history::reader::load_session_page(
                app.state(),
                a.engine,
                a.session_id,
                a.limit,
                a.before_seq,
                a.force_reload,
            )
            .await?;
            super::history_revision::response(page, a.before_seq, a.history_revision.as_deref())
        }
        "load_session_image" => {
            let a: LoadSessionImageArgs = parse_args(&raw)?;
            ser(crate::history::reader::load_session_image(a.reference, a.full).await)
        }
        "load_remote_session_page" => {
            let a: LoadRemoteSessionPageArgs = parse_args(&raw)?;
            let page = crate::history::reader::load_remote_session_page(
                app.state(),
                a.workspace_path,
                a.engine,
                a.session_id,
                a.remote_path,
                a.limit,
                a.before_seq,
                a.force_reload,
            )
            .await?;
            super::history_revision::response(page, a.before_seq, a.history_revision.as_deref())
        }
        "load_all_session_messages" => {
            let messages = load_export_messages(app, &raw).await?;
            export_payload(messages, &raw)
        }
        "read_session_file" => {
            let a: SessionFileArgs = parse_args(&raw)?;
            ser(crate::history::edit::read_session_file(app.state(), a.engine, a.session_id, a.workspace_path, a.remote_path).await)
        }
        "write_session_file" => {
            let a: WriteSessionFileArgs = parse_args(&raw)?;
            ser(crate::history::edit::write_session_file(app.state(), a.engine, a.session_id, a.content, a.expected_version, a.workspace_path, a.remote_path).await)
        }
        "open_session_file_in_default_editor" => {
            let a: EngineSessionArgs = parse_args(&raw)?;
            ser(crate::history::edit::open_session_file_in_default_editor(app.state(), a.engine, a.session_id).await)
        }
        "delete_session" => {
            let a: EngineSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::delete_session(app.state(), a.engine, a.session_id).await)
        }
        "delete_remote_session" => {
            let a: DeleteRemoteSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::delete_remote_session(
                app.state(),
                a.workspace_path,
                a.engine,
                a.session_id,
                a.remote_path,
            )
            .await)
        }
        "pin_session" => {
            let a: PinSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::pin_session(
                app.state(),
                a.engine,
                a.session_id,
                a.pinned,
            )
            .await)
        }
        "rename_session" => {
            let a: RenameSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::rename_session(
                app.state(),
                a.engine,
                a.session_id,
                a.title,
            )
            .await)
        }
        "fork_session" => {
            let a: ForkSessionArgs = parse_args(&raw)?;
            ser(crate::engine::fork::fork_session(
                app.state(),
                a.engine,
                a.session_id,
                a.at,
            )
            .await)
        }
        "remember_session_model" => {
            let a: RememberModelArgs = parse_args(&raw)?;
            ser(crate::history::reader::remember_session_model(
                app.state(),
                a.engine,
                a.session_id,
                a.model,
            )
            .await)
        }
        "add_workspace" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::history::reader::add_workspace(
                app.state(),
                a.path,
                a.meta,
                a.kind,
                a.parent_id,
            )
            .await)
        }
        "plugin_add_workspace" => {
            let a: PluginAddWorkspaceArgs = parse_args(&raw)?;
            ser(
                crate::plugin_caps::plugin_add_workspace(app.state(), a.plugin_id, a.path, a.meta)
                    .await,
            )
        }
        "remember_session_effort" => {
            let a: RememberEffortArgs = parse_args(&raw)?;
            ser(crate::history::reader::remember_session_effort(
                app.state(),
                a.engine,
                a.session_id,
                a.effort,
            )
            .await)
        }
        "remember_session_provider" => {
            let a: RememberProviderArgs = parse_args(&raw)?;
            ser(crate::history::reader::remember_session_provider(
                app.state(),
                a.engine,
                a.session_id,
                a.provider_id,
            )
            .await)
        }
        "rescan_sessions" => {
            crate::history::reader::rescan_sessions(app.state());
            Ok(Value::Null)
        }
        "record_accepted_internal_frame" => {
            let a: RecordAcceptedFrameArgs = parse_args(&raw)?;
            ser(crate::history::reader::record_accepted_internal_frame(
                app.state(),
                a.engine,
                a.session_id,
                a.frame,
                a.workspace_path,
            )
            .await)
        }
        "record_accepted_internal_frames" => {
            let a: RecordAcceptedFramesArgs = parse_args(&raw)?;
            ser(crate::history::reader::record_accepted_internal_frames(
                app.state(),
                a.engine,
                a.session_id,
                a.frames,
                a.workspace_path,
            )
            .await)
        }
        "list_workspaces" => ser(crate::history::reader::list_workspaces(app.state()).await),
        "reorder_workspaces" => {
            let a: IdsArgs = parse_args(&raw)?;
            ser(crate::history::reader::reorder_workspaces(
                app.state(),
                a.ids,
            )
            .await)
        }
        "set_workspace_pinned" => {
            let a: SetWorkspacePinnedArgs = parse_args(&raw)?;
            ser(crate::history::reader::set_workspace_pinned(
                app.state(),
                a.id,
                a.pinned,
            )
            .await)
        }
        "remove_workspace" => {
            let a: IdArgs = parse_args(&raw)?;
            ser(crate::history::reader::remove_workspace(app.state(), a.id).await)
        }
        "set_workspace_group" => {
            let a: SetWorkspaceGroupArgs = parse_args(&raw)?;
            ser(crate::history::reader::set_workspace_group(
                app.state(),
                a.id,
                a.group_id,
            )
            .await)
        }
        // files
        "list_dir" => {
            let a: ListDirArgs = parse_args(&raw)?;
            ser(crate::files::list_dir(app.state(), a.path, a.git_ignore_root).await)
        }
        "read_file" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::files::read_file(app.state(), a.path, a.encoding).await)
        }
        "write_file" => {
            let a: WriteFileArgs = parse_args(&raw)?;
            ser(
                crate::files::write_file(
                    app.state(),
                    a.path,
                    a.content,
                    a.encoding,
                    a.bom,
                    a.line_ending,
                )
                .await,
            )
        }
        "create_dir" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::files::create_dir(app.state(), a.path).await)
        }
        "create_file" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::files::create_file(app.state(), a.path).await)
        }
        "rename_item" => {
            let a: RenameItemArgs = parse_args(&raw)?;
            ser(crate::files::rename_item(app.state(), a.from, a.to).await)
        }
        "trash_item" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::files::trash_item(app.state(), a.path).await)
        }
        "duplicate_item" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::files::duplicate_item(app.state(), a.path).await)
        }
        "paste_item" => {
            let a: PasteItemArgs = parse_args(&raw)?;
            ser(crate::files::paste_item(
                app.state(),
                a.source,
                a.target_dir,
            )
            .await)
        }
        // The clipboard is the client machine's, not the host's: a LAN
        // browser tab has no file paths to hand over, so paste reports an
        // empty file list and the tree falls back to its own clipboard.
        "paste_clipboard_items" => ser(Ok::<crate::files::PasteClipboardResult, String>(
            crate::files::PasteClipboardResult {
                created: Vec::new(),
                failed: Vec::new(),
            },
        )),
        "search_text" => {
            let a: SearchTextArgs = parse_args(&raw)?;
            ser(crate::files::search_text(app.state(), a.path, a.query).await)
        }
        "search_messages" => {
            let a: SearchMessagesArgs = parse_args(&raw)?;
            ser(
                crate::history::search::search_messages(app.state(), a.query, a.limit, a.offset)
                    .await,
            )
        }
        "list_file_index" => {
            let a: FileIndexArgs = parse_args(&raw)?;
            ser(crate::files::list_file_index(app.state(), a.path, a.include_ignored).await)
        }
        "list_slash_commands" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::slash_commands::list_slash_commands(app.state(), a.path).await)
        }
        // bots & prompts (composer `#`/`!` pickers)
        "bot_list" => ser(crate::bots::bot_list().await),
        "bot_create" => {
            let a: BotCreateArgs = parse_args(&raw)?;
            ser(crate::bots::bot_create(a.input).await)
        }
        "bot_update" => {
            let a: BotUpdateArgs = parse_args(&raw)?;
            ser(crate::bots::bot_update(a.id, a.patch).await)
        }
        "bot_delete" => {
            let a: IdArgs = parse_args(&raw)?;
            ser(crate::bots::bot_delete(app.state(), a.id).await)
        }
        "bot_duplicate" => {
            let a: IdArgs = parse_args(&raw)?;
            ser(crate::bots::bot_duplicate(a.id).await)
        }
        // 记忆（memory/mcp.rs）：写入错误保持结构化（JSON 字符串过桥），
        // 远程界面才能和桌面一致地本地化「超限 / 安全扫描」。
        "memory_list" => {
            let a: MemoryListArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_list(app.state(), a.bot_id).await)
        }
        "memory_add" => {
            let a: MemoryAddArgs = parse_args(&raw)?;
            memory_ser(
                crate::memory::commands::memory_add(app.state(), a.bot_id, a.target, a.content)
                    .await,
            )
        }
        "memory_update" => {
            let a: MemoryUpdateArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_update(app.state(), a.id, a.content).await)
        }
        "memory_remove" => {
            let a: IdArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_remove(app.state(), a.id).await)
        }
        "memory_clear" => {
            let a: MemoryClearArgs = parse_args(&raw)?;
            memory_ser(
                crate::memory::commands::memory_clear(app.state(), a.bot_id, a.target).await,
            )
        }
        "memory_pending_approve" => {
            let a: IdArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_pending_approve(app.state(), a.id).await)
        }
        "memory_pending_reject" => {
            let a: IdArgs = parse_args(&raw)?;
            memory_ser(crate::memory::commands::memory_pending_reject(app.state(), a.id).await)
        }
        "memory_review" => {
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
        // built-in agent catalog (agency-agents pack)
        "list_built_in_agents" => {
            let a: LocaleArgs = parse_args(&raw)?;
            ser(crate::agent_catalog::list_built_in_agents(a.locale, app.clone()).await)
        }
        "set_built_in_agent_enabled" => {
            let a: BuiltInAgentEnabledArgs = parse_args(&raw)?;
            ser(crate::agent_catalog::set_built_in_agent_enabled(
                a.agent_id,
                a.enabled,
                app.clone(),
            )
            .await)
        }
        "set_built_in_agent_division_enabled" => {
            let a: BuiltInAgentDivisionEnabledArgs = parse_args(&raw)?;
            ser(crate::agent_catalog::set_built_in_agent_division_enabled(
                a.division_id,
                a.enabled,
                app.clone(),
            )
            .await)
        }
        "get_built_in_agent_prompt" => {
            let a: BuiltInAgentIdArgs = parse_args(&raw)?;
            ser(crate::agent_catalog::get_built_in_agent_prompt(a.agent_id, app.clone()).await)
        }
        "resolve_enabled_built_in_agent" => {
            let a: BuiltInAgentIdArgs = parse_args(&raw)?;
            ser(crate::agent_catalog::resolve_enabled_built_in_agent(a.agent_id, app.clone()).await)
        }
        "prompts_list" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_list(app.state(), a.path).await)
        }
        "prompts_dirs" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_dirs(app.state(), a.path).await)
        }
        "prompts_create" => {
            let a: PromptsCreateArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_create(
                app.state(),
                a.path,
                a.scope,
                a.name,
                a.description,
                a.argument_hint,
                a.content,
            )
            .await)
        }
        "prompts_update" => {
            let a: PromptUpdateArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_update(app.state(), a.path, a.prompt_path, a.updates).await)
        }
        "prompts_delete" => {
            let a: PromptPathArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_delete(app.state(), a.path, a.prompt_path).await)
        }
        "prompts_move" => {
            let a: PromptMoveArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_move(app.state(), a.path, a.prompt_path, a.scope).await)
        }
        // NB: grant_scope/grant_root/revoke_granted_root are intentionally
        // absent — remote clients must not widen the filesystem boundary.
        // git
        "git_status" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::git::git_status(a.path).await)
        }
        "git_repository_summaries" => {
            let a: PathsArgs = parse_args(&raw)?;
            ser(Ok(crate::git::git_repository_summaries(a.paths).await))
        }
        "git_workspace_owners" => {
            let a: PathsArgs = parse_args(&raw)?;
            ser(Ok(crate::git::git_workspace_owners(a.paths).await))
        }
        "git_file_colors" => {
            let a: GitFilesArgs = parse_args(&raw)?;
            ser(crate::git::git_file_colors(a.path, a.files).await)
        }
        "git_tree_status" => {
            let a: GitTreeArgs = parse_args(&raw)?;
            ser(crate::git::git_tree_status(a.levels).await)
        }
        "git_diff" => {
            let a: GitDiffArgs = parse_args(&raw)?;
            ser(crate::git::git_diff(a.path, a.file, a.staged).await)
        }
        "git_diff_images" => {
            let a: GitDiffArgs = parse_args(&raw)?;
            ser(crate::git::git_diff_images(a.path, a.file, a.staged).await)
        }
        "git_stage" => {
            let a: GitFilesArgs = parse_args(&raw)?;
            ser(crate::git::git_stage(a.path, a.files).await)
        }
        "git_unstage" => {
            let a: GitFilesArgs = parse_args(&raw)?;
            ser(crate::git::git_unstage(a.path, a.files).await)
        }
        // Same shared changes panel as the desktop, so the remote client's
        // 「撤销更改」 must route too (it falls through to unknown otherwise).
        "git_discard" => {
            let a: GitFilesArgs = parse_args(&raw)?;
            ser(crate::git::git_discard(a.path, a.files).await)
        }
        "git_commit" => {
            let a: GitCommitArgs = parse_args(&raw)?;
            ser(crate::git::git_commit(a.path, a.message).await)
        }
        "git_push" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::git::git_push(a.path).await)
        }
        "git_pull" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::git::git_pull(a.path).await)
        }
        "git_branches" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::git::git_branches(a.path).await)
        }
        "git_checkout" => {
            let a: GitCheckoutArgs = parse_args(&raw)?;
            ser(crate::git::git_checkout(a.path, a.branch).await)
        }
        "git_create_branch" => {
            let a: GitCreateBranchArgs = parse_args(&raw)?;
            ser(crate::git::git_create_branch(a.path, a.name).await)
        }
        "git_init" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::git::git_init(app.state(), a.path))
        }
        // open-app
        "open_workspace_in" => {
            let a: OpenWorkspaceArgs = parse_args(&raw)?;
            ser(crate::open_app::open_workspace_in(a.path, a.app, a.args).await)
        }
        "open_custom_program" => {
            let a: OpenCustomProgramArgs = parse_args(&raw)?;
            ser(crate::open_app::open_custom_program(a.executable_path, a.path).await)
        }
        "get_program_icon" => {
            let a: GetProgramIconArgs = parse_args(&raw)?;
            ser(crate::open_app::get_program_icon(a.executable_path).await)
        }
        "reveal_in_file_manager" => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::open_app::reveal_in_file_manager(a.path).await)
        }
        // terminal
        "terminal_host_info" => ser(Ok(crate::terminal::terminal_host_info())),
        "terminal_open" => {
            let a: TerminalOpenArgs = parse_args(&raw)?;
            ser(crate::terminal::terminal_open(a.id, a.cwd, a.cols, a.rows, app.state()).await)
        }
        "terminal_write" => {
            let a: TerminalWriteArgs = parse_args(&raw)?;
            ser(crate::terminal::terminal_write(a.id, a.data, app.state()).await)
        }
        "terminal_resize" => {
            let a: TerminalResizeArgs = parse_args(&raw)?;
            ser(crate::terminal::terminal_resize(a.id, a.cols, a.rows, app.state()).await)
        }
        "terminal_close" => {
            let a: IdArgs = parse_args(&raw)?;
            ser(crate::terminal::terminal_close(a.id, app.state()).await)
        }
        // metrics
        "app_metrics" => ser(crate::metrics::app_metrics(app.state())),
        "performance_diagnostics" => ser(crate::metrics::performance_diagnostics(app.state())),
        "performance_diagnostics_enabled" => {
            ser(crate::metrics::performance_diagnostics_enabled(app.state()))
        }
        "performance_diagnostics_set_enabled" => {
            let args: DiagnosticsEnabledArgs = parse_args(&raw)?;
            ser(crate::metrics::performance_diagnostics_set_enabled(
                args.enabled,
                app.state(),
                app.state(),
            ))
        }
        // web access: phones may read status. Starting, stopping and pointing
        // the bridge or relay, unattended autostart, worker deploys and device
        // approval are refused before this match (desktop_only_refusal).
        "web_access_status" => ser(Ok(web_access_status(app.clone()))),
        "web_relay_status" => ser(Ok(crate::relay::web_relay_status(app.clone()))),
        "web_devices" => ser(web_devices(app.clone())),
        // Revoking only narrows access, so a phone may still do it.
        "web_device_revoke" => {
            let a: DeviceIdArgs = parse_args(&raw)?;
            ser(web_device_revoke(app.clone(), a.id).await)
        }
        // plugins (plan §9 risk table ruling): read commands ride the bridge
        // so web clients render plugin UI; install/uninstall/enable stay
        // desktop-only. Storage writes ride it too: the same authenticated
        // device already reads plugin state, and plugins call `storage.set`
        // fire-and-forget, so falling through to unknown turned a routine
        // save into an unhandled rejection (the web crash report). Writes go
        // through the desktop command's own enabled/quarantined guard.
        "plugin_list" => ser(crate::plugins::plugin_list(app.state()).await),
        "plugin_read_artwork" => {
            let a: PluginReadArtworkArgs = parse_args(&raw)?;
            ser(crate::plugins::plugin_read_artwork(a.id, a.path))
        }
        "plugin_read_file" => {
            let a: PluginReadFileArgs = parse_args(&raw)?;
            ser(crate::plugins::plugin_read_file(a.id, a.name))
        }
        "plugin_storage_get" => {
            let a: PluginStorageKeyArgs = parse_args(&raw)?;
            ser(crate::plugins::plugin_storage_get(app.state(), a.id, a.key))
        }
        "plugin_storage_set" => {
            let a: PluginStorageSetArgs = parse_args(&raw)?;
            ser(crate::plugins::plugin_storage_set(
                app.state(),
                a.id,
                a.key,
                a.value,
            )
            .await)
        }
        "plugin_storage_delete" => {
            let a: PluginStorageKeyArgs = parse_args(&raw)?;
            ser(crate::plugins::plugin_storage_delete(
                app.state(),
                a.id,
                a.key,
            )
            .await)
        }
        // Asset capabilities use the same authenticated bridge and the same
        // backend permission gates as desktop; they grant no general file
        // access, so unlike document-storage writes they are routed here.
        "plugin_asset_grant_directory" => {
            let a: PluginAssetPathArgs = parse_args(&raw)?;
            ser(crate::plugins::assets::plugin_asset_grant_directory(a.plugin_id, a.path).await)
        }
        "plugin_asset_grant_file" => {
            let a: PluginAssetPathArgs = parse_args(&raw)?;
            ser(crate::plugins::assets::plugin_asset_grant_file(a.plugin_id, a.path).await)
        }
        "plugin_asset_list_directories" => {
            let a: PluginAssetIdArgs = parse_args(&raw)?;
            ser(crate::plugins::assets::plugin_asset_list_directories(a.plugin_id))
        }
        "plugin_asset_revoke_directory" => {
            let a: PluginAssetRevokeArgs = parse_args(&raw)?;
            ser(crate::plugins::assets::plugin_asset_revoke_directory(a.plugin_id, a.grant_id))
        }
        "plugin_reveal_path" => {
            let a: PluginAssetPathArgs = parse_args(&raw)?;
            ser(crate::plugins::assets::plugin_reveal_path(a.plugin_id, a.path).await)
        }
        // Marketplace browsing is read-only too, so the web client renders
        // the market page; plugin_install_from_marketplace stays desktop-only.
        "plugin_fetch_index" => ser(crate::plugins::market::plugin_fetch_index(false).await),
        "plugin_fetch_featured" => ser(crate::plugins::market::plugin_fetch_featured(false).await),
        "plugin_fetch_market_readme" => {
            let a: PluginIdArgs = parse_args(&raw)?;
            ser(crate::plugins::market::plugin_fetch_market_readme(a.id).await)
        }
        "plugin_check_updates" => ser(crate::plugins::market::plugin_check_updates().await),
        _ => Err(format!("unknown command: {cmd}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_filters_before_transport_and_counts_unicode_tool_truncation() {
        let tool = crate::history::Message {
            seq: 1, compact_command_seq: None, role: "tool".into(), text: "read".into(),
            ts: None, path: None, tool_call_id: None,
            args: Some(serde_json::json!({"blob": "x".repeat(10_010)})),
            result: Some(Value::String("🙂".repeat(10_005))),
            todos: None, usage: None, model: None, effort: None, duration_ms: None, images: vec![],
        };
        let mut thinking = tool.clone();
        thinking.role = "thinking".into();
        let hidden = serde_json::json!({"includeTools":false,"includeThinking":false});
        assert_eq!(export_payload(vec![tool.clone(), thinking], &hidden).unwrap(), serde_json::json!([]));
        let visible = export_payload(vec![tool.clone()], &serde_json::json!({"includeTools":true})).unwrap();
        assert_eq!(visible[0]["args"].as_str().unwrap().chars().count(), 10_000);
        assert!(visible[0]["argsOmitted"].as_u64().unwrap() > 10);
        assert_eq!(visible[0]["argsLang"], "json");
        assert_eq!(visible[0]["result"].as_str().unwrap().chars().count(), 10_000);
        assert_eq!(visible[0]["resultOmitted"], 5);
        assert!(visible[0].get("resultLang").is_none());
        // Direct JSON serialization matches the Value path without building an intermediate Value array.
        let direct_json = export_payload_json(vec![tool], &serde_json::json!({"includeTools":true})).unwrap();
        let reparsed: Value = serde_json::from_str(&direct_json).unwrap();
        assert_eq!(reparsed, visible);
    }

    #[test]
    fn export_tool_truncation_matches_js_key_order_and_integral_floats() {
        // Parse from raw JSON so preserve_order keeps original non-JS key order
        // and preserves `1.0` as an f64 before truncation.
        let blob = "z".repeat(10_020);
        let raw_args: Value = serde_json::from_str(&format!(
            r#"{{"b":1.0,"negZero":-0.0,"big":1e20,"frac":1.5,"10":"ten","2":"two","00":"z2","01":"pad","+1":"plus","-0":"negStr","4294967294":"maxIdx","4294967295":"max","0":"zero","nested":{{"k":"v","3":"three","1":"one"}},"blob":"{blob}"}}"#
        ))
        .unwrap();
        let raw_result: Value = serde_json::from_str(&format!(
            r#"{{"tail":"ok","2":"second","0":"first","dump":"{blob}"}}"#
        ))
        .unwrap();
        assert!(needs_js_json_normalization(&raw_args));
        assert!(needs_js_json_normalization(&raw_result));
        assert!(!needs_js_json_normalization(&serde_json::json!({
            "0": "ok",
            "2": "ok",
            "blob": blob,
            "count": 42
        })));

        let tool = crate::history::Message {
            seq: 1, compact_command_seq: None, role: "tool".into(), text: "inspect".into(),
            ts: None, path: None, tool_call_id: None,
            args: Some(raw_args),
            result: Some(raw_result),
            todos: None, usage: None, model: None, effort: None, duration_ms: None, images: vec![],
        };
        let visible = export_payload(vec![tool], &serde_json::json!({"includeTools":true})).unwrap();
        let truncated = visible[0]["args"].as_str().unwrap();
        assert_eq!(truncated.chars().count(), MAX_EXPORT_TOOL_PAYLOAD_CHARS);
        assert_eq!(visible[0]["argsLang"], "json");
        assert!(visible[0]["argsOmitted"].as_u64().unwrap() > 0);
        // Matches JS JSON.stringify(v, null, 2): array indices ascending first (0..=2^32-2),
        // then non-index keys in original insertion order, safe integral floats as integers,
        // and >2^53 floats left intact without i64 saturation.
        let expected_prefix = concat!(
            "{\n",
            "  \"0\": \"zero\",\n",
            "  \"2\": \"two\",\n",
            "  \"10\": \"ten\",\n",
            "  \"4294967294\": \"maxIdx\",\n",
            "  \"b\": 1,\n",
            "  \"negZero\": 0,\n",
            "  \"big\": 1e+20,\n",
            "  \"frac\": 1.5,\n",
            "  \"00\": \"z2\",\n",
            "  \"01\": \"pad\",\n",
            "  \"+1\": \"plus\",\n",
            "  \"-0\": \"negStr\",\n",
            "  \"4294967295\": \"max\",\n",
            "  \"nested\": {\n",
            "    \"1\": \"one\",\n",
            "    \"3\": \"three\",\n",
            "    \"k\": \"v\"\n",
            "  },\n",
            "  \"blob\": \"zzzz"
        );
        assert!(
            truncated.starts_with(expected_prefix),
            "unexpected prefix:\n{}",
            &truncated[..truncated.len().min(420)]
        );

        let truncated_result = visible[0]["result"].as_str().unwrap();
        assert_eq!(truncated_result.chars().count(), MAX_EXPORT_TOOL_PAYLOAD_CHARS);
        assert_eq!(visible[0]["resultLang"], "json");
        assert!(visible[0]["resultOmitted"].as_u64().unwrap() > 0);
        assert!(truncated_result.starts_with("{\n  \"0\": \"first\",\n  \"2\": \"second\",\n  \"tail\": \"ok\","));

        // If normalizing `.0` floats brings the pretty output back under MAX_EXPORT_TOOL_PAYLOAD_CHARS,
        // the payload must stay un-truncated.
        let floats: Vec<String> = (0..1_500).map(|_| "1.0".to_string()).collect();
        let raw_near_limit: Value = serde_json::from_str(&format!("[{}]", floats.join(","))).unwrap();
        let pretty_raw = serde_json::to_string_pretty(&raw_near_limit).unwrap();
        assert!(pretty_raw.chars().count() > MAX_EXPORT_TOOL_PAYLOAD_CHARS);
        let normalized_pretty =
            serde_json::to_string_pretty(&normalize_value_for_js_json(&raw_near_limit)).unwrap();
        assert!(normalized_pretty.chars().count() <= MAX_EXPORT_TOOL_PAYLOAD_CHARS);
        let near_tool = crate::history::Message {
            seq: 2, compact_command_seq: None, role: "tool".into(), text: "nums".into(),
            ts: None, path: None, tool_call_id: None,
            args: Some(raw_near_limit),
            result: None,
            todos: None, usage: None, model: None, effort: None, duration_ms: None, images: vec![],
        };
        let near_out = export_payload(vec![near_tool], &serde_json::json!({"includeTools":true})).unwrap();
        assert!(near_out[0]["args"].is_array());
        assert!(near_out[0].get("argsOmitted").is_none());
    }

    #[test]
    fn remote_access_management_is_refused_with_a_desktop_only_error() {
        for cmd in [
            "web_relay_start",
            "web_relay_stop",
            "web_relay_unattended",
            "web_relay_unattended_set",
            "relay_deploy_pack",
            "relay_deploy",
            "web_device_approve",
            "prepare_pi_workspace_trust",
            "get_pi_workspace_trust",
            "set_pi_workspace_trust",
            "get_omp_workspace_extensions",
            "set_omp_workspace_extensions",
        ] {
            let error = desktop_only_refusal(cmd).unwrap_or_else(|| panic!("{cmd} must be refused"));
            assert!(error.starts_with(DESKTOP_ONLY_PREFIX), "{error}");
        }
        // Reading status and revoking a device stay available to phones.
        for cmd in ["web_relay_status", "web_devices", "web_device_revoke", "send_message"] {
            assert!(desktop_only_refusal(cmd).is_none(), "{cmd}");
        }
    }

    #[test]
    fn remote_settings_updates_keep_the_desktop_owned_fields() {
        let mut current = crate::settings::AppSettings::default();
        current.web_auth_enabled = true;
        current.web_auth_key = Some("desktop-key".into());
        current.web_relay_url = Some("https://relay.example".into());
        current.web_relay_key = Some("relay-secret".into());
        current.web_relay_unattended = Some(false);
        current.web_access_auto_start = Some(false);
        current.web_access_port = Some(8765);
        current.web_access_token = Some("lan-token".into());
        current.analytics_enabled = Some(false);

        let mut incoming = crate::settings::AppSettings::default();
        incoming.language = "en".into();
        incoming.web_auth_enabled = false;
        incoming.web_auth_key = None;
        incoming.web_relay_url = Some("https://attacker.example".into());
        incoming.web_relay_key = Some("attacker".into());
        incoming.web_relay_unattended = Some(true);
        incoming.web_access_auto_start = Some(true);
        incoming.web_access_port = Some(1);
        incoming.web_access_token = Some("attacker".into());
        incoming.analytics_enabled = Some(true);

        let merged = keep_desktop_owned_settings(incoming, &current);
        assert_eq!(merged.language, "en", "ordinary fields still follow the client");
        assert!(merged.web_auth_enabled);
        assert_eq!(merged.web_auth_key.as_deref(), Some("desktop-key"));
        assert_eq!(merged.web_relay_url.as_deref(), Some("https://relay.example"));
        assert_eq!(merged.web_relay_key.as_deref(), Some("relay-secret"));
        assert_eq!(merged.web_relay_unattended, Some(false));
        assert_eq!(merged.web_access_auto_start, Some(false));
        assert_eq!(merged.web_access_port, Some(8765));
        assert_eq!(merged.web_access_token.as_deref(), Some("lan-token"));
        assert_eq!(merged.analytics_enabled, Some(false));
    }

    #[test]
    fn workspace_extensions_remote_preferences_cannot_change_desktop_grants() {
        use crate::workspace_extensions::{omp_enabled, save_omp, save_pi, trusted_pi_root};
        let scratch = crate::plugins::test_support::Scratch::new();
        let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
        let path = scratch.0.to_str().unwrap();
        db.0.lock().execute("INSERT INTO workspaces(id,path,name) VALUES('w',?1,'w')", [path]).unwrap();
        for enabled in [false, true] {
            save_omp(&db, enabled).unwrap();
            save_pi(&db, "w", path, enabled).unwrap();
            for incoming in [
                serde_json::json!({"language":"en"}),
                serde_json::json!({"language":"en", "ompWorkspaceExtensions":!enabled,
                    "piApprovedWorkspacePaths": if enabled { vec![] } else { vec![path] }}),
            ] {
                let merged = keep_desktop_owned_settings(
                    serde_json::from_value(incoming).unwrap(), &crate::settings::AppSettings::default(),
                );
                assert_eq!(merged.language, "en");
                assert!(!merged.bin_overrides.contains_key("ompWorkspaceExtensions"));
                assert!(!merged.bin_overrides.contains_key("piApprovedWorkspacePaths"));
                assert_eq!(omp_enabled(&db).unwrap(), enabled);
                assert_eq!(trusted_pi_root(&db, path, None).unwrap().is_some(), enabled);
            }
        }
    }

    #[test]
    fn remote_sends_never_mount_the_computer_use_driver() {
        assert_eq!(remote_computer_use(Some(true)), None);
        assert_eq!(remote_computer_use(None), None);
    }

    #[test]
    fn save_markdown_export_is_never_routed_to_web_bridge() {
        // Desktop-only OS save dialog + host filesystem write must stay off the
        // remote web command router.
        let source = include_str!("dispatch.rs");
        assert!(
            !source.contains("\"save_markdown_export\" =>"),
            "save_markdown_export must stay desktop-only and never be dispatched from web"
        );
    }
}
