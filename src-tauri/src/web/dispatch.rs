use serde::Deserialize;
use serde_json::Value;
use tauri::Manager;

use super::{web_access_status, web_device_revoke, web_devices};

// One explicit allowlist per domain. An entry's identifier is its exact wire
// name. The same entry defines a typed action and its handler, so an added
// desktop command is never reachable here merely because it exists.
// Only the selected action consumes the owned JSON. Commands without an
// argument type ignore the input as before (including omitted/null args).
macro_rules! routes {
    (
        $domain:ident($($app:ident)?) $($mode:ident)?;
        $($cmd:ident $(($arg:ident: $ty:ty))? => $handler:expr),+ $(,)?
    ) => {
        #[allow(non_camel_case_types)] // Keep the wire spelling verbatim.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(super) enum Action { $($cmd),+ }

        pub(super) const ROUTES: &[(&str, Route)] = &[
            $((stringify!($cmd), Route::$domain(Action::$cmd))),+
        ];

        pub(super) $($mode)? fn invoke(
            action: Action,
            $($app: &tauri::AppHandle,)?
            raw: Value,
        ) -> Result<Value, String> {
            match action {
                $(Action::$cmd => {
                    $(let $arg: $ty = parse_args(raw)?;)?
                    $handler
                }),+
            }
        }
    };
}

mod attachments;
mod bots;
mod engine;
mod files;
mod git;
mod history;
mod plugin_host;
mod plugins;
mod prompts;
mod providers;
mod session_files;
mod sessions;
mod settings;
mod status;
mod terminal;
#[cfg(test)]
mod tests;
mod workspaces;

fn parse_args<T: serde::de::DeserializeOwned>(raw: Value) -> Result<T, String> {
    serde_json::from_value(raw).map_err(|e| format!("invalid args: {e}"))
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

/// Use the same number spelling and object key order as JSON.stringify.
/// Delegate indentation, string escaping and container layout to serde_json.
struct JsValue<'a>(&'a Value);

impl serde::Serialize for JsValue<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by_key(|(key, _)| js_array_index(key).unwrap_or(u32::MAX));
                serializer.collect_map(entries.into_iter().map(|(k, v)| (k, JsValue(v))))
            }
            Value::Array(items) => serializer.collect_seq(items.iter().map(JsValue)),
            Value::Number(num)
                if num
                    .as_i64()
                    .is_some_and(|n| n.unsigned_abs() <= 9_007_199_254_740_991) =>
            {
                num.serialize(serializer)
            }
            Value::Number(num) => {
                let mut buffer = ryu_js::Buffer::new();
                let text = buffer.format(
                    num.as_f64()
                        .ok_or_else(|| serde::ser::Error::custom("invalid export number"))?,
                );
                serde_json::value::RawValue::from_string(text.to_owned())
                    .map_err(serde::ser::Error::custom)?
                    .serialize(serializer)
            }
            other => other.serialize(serializer),
        }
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
        let trimmed =
            text.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
        (trimmed, None)
    } else {
        formatted = serde_json::to_string_pretty(&JsValue(value)).map_err(|e| e.to_string())?;
        (formatted.as_str(), Some("json"))
    };
    let Some((boundary, _)) = text.char_indices().nth(MAX_EXPORT_TOOL_PAYLOAD_CHARS) else {
        if value.as_str().is_some_and(|raw| raw.len() != text.len()) {
            *slot = Some(Value::String(text.to_owned()));
        }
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
    let a: session_files::SessionFileArgs = parse_args(raw.clone())?;
    crate::history::reader::load_all_session_messages(
        app.state(),
        a.engine,
        a.session_id,
        a.workspace_path,
        a.remote_path,
        raw["expectedFilePath"].as_str().map(str::to_owned),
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
struct PathsArgs {
    paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EngineSessionArgs {
    engine: String,
    session_id: String,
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
struct IdArgs {
    id: String,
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
    incoming.prompt_suggestions = current.prompt_suggestions;
    crate::settings::discard_legacy_extension_settings(&mut incoming);
    incoming
}

/// Each domain owns its exact wire names. Selecting a typed action before
/// decoding arguments keeps unknown requests out of every domain handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Providers(providers::Action),
    Settings(settings::Action),
    Engine(engine::Action),
    PluginHost(plugin_host::Action),
    Attachments(attachments::Action),
    History(history::Action),
    SessionFiles(session_files::Action),
    Sessions(sessions::Action),
    Workspaces(workspaces::Action),
    Files(files::Action),
    Bots(bots::Action),
    Prompts(prompts::Action),
    Git(git::Action),
    Terminal(terminal::Action),
    Status(status::Action),
    Plugins(plugins::Action),
}

const GROUPS: &[&[(&str, Route)]] = &[
    providers::ROUTES,
    settings::ROUTES,
    engine::ROUTES,
    plugin_host::ROUTES,
    attachments::ROUTES,
    history::ROUTES,
    session_files::ROUTES,
    sessions::ROUTES,
    workspaces::ROUTES,
    files::ROUTES,
    bots::ROUTES,
    prompts::ROUTES,
    git::ROUTES,
    terminal::ROUTES,
    status::ROUTES,
    plugins::ROUTES,
];

// NB: cli_credential_consent_* / cli_credential_sources are
// intentionally absent — only the desktop user may allow reading
// local CLI logins (src-tauri/src/usage_limits/consent.rs).
// NB: grant_scope/grant_root/revoke_granted_root are intentionally
// absent — remote clients must not widen the filesystem boundary.

fn resolve(cmd: &str) -> Result<Route, String> {
    if let Some(refusal) = desktop_only_refusal(cmd) {
        return Err(refusal);
    }

    static ROUTES: std::sync::LazyLock<std::collections::HashMap<&str, Route>> =
        std::sync::LazyLock::new(|| {
            GROUPS
                .iter()
                .flat_map(|group| group.iter().copied())
                .collect()
        });

    ROUTES
        .get(cmd)
        .copied()
        .ok_or_else(|| format!("unknown command: {cmd}"))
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
    match resolve(cmd)? {
        Route::Providers(action) => providers::invoke(action, app, raw),
        Route::Settings(action) => settings::invoke(action, app, raw).await,
        Route::Engine(action) => engine::invoke(action, app, raw).await,
        Route::PluginHost(action) => plugin_host::invoke(action, app, raw).await,
        Route::Attachments(action) => attachments::invoke(action, raw),
        Route::History(action) => history::invoke(action, app, raw).await,
        Route::SessionFiles(action) => session_files::invoke(action, app, raw).await,
        Route::Sessions(action) => sessions::invoke(action, app, raw).await,
        Route::Workspaces(action) => workspaces::invoke(action, app, raw).await,
        Route::Files(action) => files::invoke(action, app, raw).await,
        Route::Bots(action) => bots::invoke(action, app, raw).await,
        Route::Prompts(action) => prompts::invoke(action, app, raw).await,
        Route::Git(action) => git::invoke(action, app, raw).await,
        Route::Terminal(action) => terminal::invoke(action, app, raw).await,
        Route::Status(action) => status::invoke(action, app, raw).await,
        Route::Plugins(action) => plugins::invoke(action, app, raw).await,
    }
}
