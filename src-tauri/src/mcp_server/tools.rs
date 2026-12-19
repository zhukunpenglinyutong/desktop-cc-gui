//! The tools the MCP server offers. Worktree and session work is handed to
//! the desktop window, which runs it through the same paths as the sidebar
//! and the chat composer, so what a client starts shows up like the user's own.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{Emitter, Manager};

use super::McpServerState;

/// Event the desktop window answers with `mcp_server_reply`.
pub(super) const REQUEST_EVENT: &str = "mcp-server://request";
const MAIN_WINDOW: &str = "main";
/// Creating a worktree fetches the PR, which can take a while on a big repo.
const DESKTOP_TIMEOUT: Duration = Duration::from_secs(240);
/// The longest a wait_session call holds: under the ~300 s a Node fetch
/// waits for response headers. Also its default: a long review would
/// otherwise spend a bot's step budget on polling.
const MAX_WAIT_SECONDS: u64 = 240;
const MAX_PROMPT_CHARS: usize = 200_000;
/// Against one plugin flooding every client's tools/list.
const MAX_PLUGIN_TOOLS: usize = 128;
/// MCP's limit on a tool name.
const MAX_TOOL_NAME_CHARS: usize = 128;

pub(super) fn exists(state: &McpServerState, name: &str) -> bool {
    list(state)
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == name))
}

/// The built-in tools, then the ones plugins offer.
pub(super) fn list(state: &McpServerState) -> Value {
    let mut tools = builtin();
    if let Some(list) = tools.as_array_mut() {
        list.extend(state.plugin_tools.lock().iter().cloned());
    }
    tools
}

/// Checks the plugin tools the window syncs and shapes them as tools/list
/// entries. Plugin tool names carry `__` (`<pluginId>__<key>`), which no
/// built-in name does, so they can't shadow one.
pub(super) fn plugin_tool_entries(tools: Vec<super::PluginTool>) -> Result<Vec<Value>, String> {
    if tools.len() > MAX_PLUGIN_TOOLS {
        return Err(format!(
            "plugins offer {} tools; the limit is {MAX_PLUGIN_TOOLS}",
            tools.len()
        ));
    }
    tools
        .into_iter()
        .map(|tool| {
            let valid_name = tool.name.len() <= MAX_TOOL_NAME_CHARS
                && tool.name.contains("__")
                && tool.name.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
                });
            if !valid_name {
                return Err(format!("invalid plugin tool name {:?}", tool.name));
            }
            if tool.input_schema["type"] != "object" {
                return Err(format!(
                    "{} inputSchema must be an object schema",
                    tool.name
                ));
            }
            Ok(json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.input_schema,
            }))
        })
        .collect()
}

fn builtin() -> Value {
    json!([
        {
            "name": "open_pr_worktree",
            "description": "Create a git worktree for a GitHub pull request in a repository open in CC GUI, or return the one already made for that PR. It shows in the CC GUI sidebar under the repository. Returns the worktree path to start sessions in.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string", "description": "Absolute path of the repository as opened in CC GUI." },
                    "pr": { "type": "string", "description": "The pull request: its number, #number, or GitHub URL." }
                },
                "required": ["repo_path", "pr"]
            }
        },
        {
            "name": "start_session",
            "description": "Start a new CC GUI session in a workspace or worktree and send it the first prompt. It shows in the CC GUI sidebar, where the user can watch it. Returns a run_id at once: call wait_session with it for the answer, and keep the session_id it reports to follow up with send_message.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace_path": { "type": "string", "description": "Absolute path of a workspace or worktree open in CC GUI." },
                    "prompt": { "type": "string", "description": "The first message, sent as written." },
                    "engine": { "type": "string", "description": "The coding agent CLI, e.g. claude or codex. Defaults to claude." },
                    "model": { "type": "string", "description": "Model for the engine, e.g. claude-opus-5-5. Defaults to the user's choice in CC GUI." },
                    "effort": { "type": "string", "description": "Reasoning effort, e.g. low, medium, high, xhigh, max. Defaults to the user's choice in CC GUI." }
                },
                "required": ["workspace_path", "prompt"]
            }
        },
        {
            "name": "send_message",
            "description": "Send a follow-up message to an existing CC GUI session, in the same conversation. Fails while that session is still running. Returns a run_id at once: call wait_session with it for the answer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace_path": { "type": "string", "description": "The workspace or worktree the session runs in." },
                    "session_id": { "type": "string", "description": "The session_id wait_session reported." },
                    "prompt": { "type": "string", "description": "The message, sent as written." },
                    "engine": { "type": "string", "description": "The session's engine. Defaults to claude." }
                },
                "required": ["workspace_path", "session_id", "prompt"]
            }
        },
        {
            "name": "wait_session",
            "description": "Wait for a run to finish, up to 4 minutes per call, and return its status (running, done, error or stopped), the session_id and the last answer. While the status is running, call it again.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string", "description": "The run_id start_session or send_message returned." },
                    "timeout_seconds": { "type": "integer", "description": "How long this call waits, 1 to 240; defaults to 240. Pass less if your client gives up on tool calls sooner." }
                },
                "required": ["run_id"]
            }
        },
        {
            "name": "stop_session",
            "description": "Stop a run that start_session or send_message started.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string", "description": "The run_id to stop." }
                },
                "required": ["run_id"]
            }
        }
    ])
}

/// Runs a tool and wraps the outcome as an MCP tool result.
pub(super) async fn call(app: &tauri::AppHandle, name: &str, arguments: Value) -> Value {
    match run(app, name, arguments).await {
        Ok(value) => json!({
            "content": [{ "type": "text", "text": value.to_string() }],
            "isError": false,
        }),
        Err(error) => json!({
            "content": [{ "type": "text", "text": error }],
            "isError": true,
        }),
    }
}

async fn run(app: &tauri::AppHandle, name: &str, arguments: Value) -> Result<Value, String> {
    match name {
        "open_pr_worktree" => {
            let args: OpenPrWorktree = parse(arguments)?;
            let repo_path = absolute_path(&args.repo_path, "repo_path")?;
            let pr = match args.pr {
                Value::String(text) if !text.trim().is_empty() => text.trim().to_string(),
                Value::Number(number) => number.to_string(),
                _ => return Err("pr must be a PR number, #number or GitHub URL".into()),
            };
            ask_desktop(
                app,
                "open_pr_worktree",
                json!({ "repoPath": repo_path, "pr": pr }),
            )
            .await
        }
        "start_session" => {
            let args: StartSession = parse(arguments)?;
            let request = json!({
                "engine": engine_of(args.engine),
                "workspacePath": absolute_path(&args.workspace_path, "workspace_path")?,
                "prompt": prompt_of(args.prompt)?,
                "model": non_empty(args.model),
                "effort": non_empty(args.effort),
                "sessionId": null,
            });
            start_run(app, request).await
        }
        "send_message" => {
            let args: SendMessage = parse(arguments)?;
            let session_id = non_empty(Some(args.session_id)).ok_or("session_id is empty")?;
            let request = json!({
                "engine": engine_of(args.engine),
                "workspacePath": absolute_path(&args.workspace_path, "workspace_path")?,
                "prompt": prompt_of(args.prompt)?,
                "model": null,
                "effort": null,
                "sessionId": session_id,
            });
            start_run(app, request).await
        }
        "wait_session" => {
            let args: WaitSession = parse(arguments)?;
            let seconds = args
                .timeout_seconds
                .unwrap_or(MAX_WAIT_SECONDS)
                .clamp(1, MAX_WAIT_SECONDS);
            let runs = Arc::clone(&app.state::<McpServerState>().runs);
            let processes = Arc::clone(&app.state::<crate::AppState>().processes);
            let run_id = args.run_id;
            let live = [run_id.clone()];
            runs.wait(
                &run_id,
                Duration::from_secs(seconds),
                || !processes.live_run_ids(&live).is_empty(),
                || processes.is_awaiting_followup(&run_id),
            )
            .await
        }
        "stop_session" => {
            let args: RunRef = parse(arguments)?;
            let processes = Arc::clone(&app.state::<crate::AppState>().processes);
            let run_id = args.run_id;
            app.state::<McpServerState>()
                .runs
                .request_stop(&run_id, || processes.is_awaiting_followup(&run_id))?;
            // `kill` spawns its reader-abort timer, so it needs the runtime.
            let stopped = tauri::async_runtime::spawn_blocking(move || processes.kill(&run_id))
                .await
                .map_err(|error| format!("stop failed: {error}"))?;
            Ok(json!({ "stopped": stopped }))
        }
        // Only plugin tools get here: the caller checked `exists` first.
        _ => {
            ask_desktop(
                app,
                "plugin_tool",
                json!({ "name": name, "args": arguments }),
            )
            .await
        }
    }
}

/// Detached from the request: a client that disconnects mid-way must not
/// leave a session running that can never be waited on or stopped.
async fn start_run(app: &tauri::AppHandle, request: Value) -> Result<Value, String> {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let started = ask_desktop(&app, "run", request).await?;
        let run_id = started["runId"]
            .as_str()
            .ok_or("CC GUI did not report the run")?
            .to_string();
        app.state::<McpServerState>().runs.adopt(&run_id);
        Ok(json!({ "run_id": run_id, "session_id": started["sessionId"] }))
    })
    .await
    .map_err(|error| format!("start failed: {error}"))?
}

/// Hands a request to the desktop window and waits for its `mcp_server_reply`.
/// Sent to the main window only: LAN web clients never see these requests.
async fn ask_desktop(app: &tauri::AppHandle, kind: &str, args: Value) -> Result<Value, String> {
    if app.get_webview_window(MAIN_WINDOW).is_none() {
        return Err("CC GUI's window is not open".into());
    }
    let state = app.state::<McpServerState>();
    let (reply, answer) = tokio::sync::oneshot::channel();
    let pending = Pending::insert(&state, reply);
    app.emit_to(
        MAIN_WINDOW,
        REQUEST_EVENT,
        json!({ "requestId": pending.request_id, "kind": kind, "args": args }),
    )
    .map_err(|error| format!("could not reach CC GUI's window: {error}"))?;
    match tokio::time::timeout(DESKTOP_TIMEOUT, answer).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("CC GUI dropped the request".into()),
        Err(_) => Err("CC GUI did not answer in time".into()),
    }
}

type Reply = tokio::sync::oneshot::Sender<Result<Value, String>>;

/// A request waiting on the window. Dropping it forgets the request, so
/// one abandoned midway (client gone, server switched off) does not linger.
struct Pending<'a> {
    state: &'a McpServerState,
    request_id: String,
}

impl<'a> Pending<'a> {
    fn insert(state: &'a McpServerState, reply: Reply) -> Self {
        let request_id = uuid::Uuid::new_v4().to_string();
        state.pending.lock().insert(request_id.clone(), reply);
        Self { state, request_id }
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.state.pending.lock().remove(&self.request_id);
    }
}

#[derive(Deserialize)]
struct OpenPrWorktree {
    repo_path: String,
    pr: Value,
}

#[derive(Deserialize)]
struct StartSession {
    workspace_path: String,
    prompt: String,
    engine: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

#[derive(Deserialize)]
struct SendMessage {
    workspace_path: String,
    session_id: String,
    prompt: String,
    engine: Option<String>,
}

#[derive(Deserialize)]
struct WaitSession {
    run_id: String,
    timeout_seconds: Option<u64>,
}

#[derive(Deserialize)]
struct RunRef {
    run_id: String,
}

fn parse<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, String> {
    serde_json::from_value(arguments).map_err(|error| format!("invalid arguments: {error}"))
}

fn absolute_path(path: &str, field: &str) -> Result<String, String> {
    let trimmed = path.trim();
    if !std::path::Path::new(trimmed).is_absolute() {
        return Err(format!("{field} must be an absolute path"));
    }
    Ok(trimmed.to_string())
}

fn prompt_of(prompt: String) -> Result<String, String> {
    if prompt.trim().is_empty() {
        return Err("prompt is empty".into());
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(format!(
            "prompt is longer than {MAX_PROMPT_CHARS} characters"
        ));
    }
    Ok(prompt)
}

fn engine_of(engine: Option<String>) -> String {
    non_empty(engine).unwrap_or_else(|| "claude".into())
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_abandoned_desktop_request_is_forgotten() {
        let state = McpServerState::default();
        let (reply, _answer) = tokio::sync::oneshot::channel();
        let pending = Pending::insert(&state, reply);
        assert_eq!(state.pending.lock().len(), 1);

        drop(pending);

        assert!(state.pending.lock().is_empty());
    }

    #[test]
    fn lists_five_tools_with_their_required_inputs() {
        let tools = list(&McpServerState::default());
        let names: Vec<&str> = tools
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "open_pr_worktree",
                "start_session",
                "send_message",
                "wait_session",
                "stop_session"
            ]
        );
    }

    #[test]
    fn knows_its_tools_by_name() {
        let state = McpServerState::default();
        assert!(exists(&state, "wait_session"));
        assert!(!exists(&state, "delete_everything"));
    }

    fn plugin_tool(name: &str, schema: Value) -> super::super::PluginTool {
        super::super::PluginTool {
            name: name.into(),
            description: "Mark a PR".into(),
            input_schema: schema,
        }
    }

    #[test]
    fn lists_plugin_tools_after_its_own() {
        let state = McpServerState::default();
        *state.plugin_tools.lock() = plugin_tool_entries(vec![plugin_tool(
            "github-tasks__mark_pr",
            json!({ "type": "object" }),
        )])
        .unwrap();

        let tools = list(&state);

        assert_eq!(tools[5]["name"], "github-tasks__mark_pr");
        assert_eq!(tools[5]["inputSchema"], json!({ "type": "object" }));
        assert!(exists(&state, "github-tasks__mark_pr"));
    }

    #[test]
    fn refuses_plugin_tools_that_could_pass_for_its_own_or_break_clients() {
        let object = json!({ "type": "object" });
        for name in [
            "wait_session",
            "github-tasks__Mark",
            "a__b c",
            &format!("p__{}", "x".repeat(130)),
        ] {
            assert!(
                plugin_tool_entries(vec![plugin_tool(name, object.clone())]).is_err(),
                "{name}"
            );
        }
        assert!(
            plugin_tool_entries(vec![plugin_tool("p__x", json!({ "type": "string" }))]).is_err()
        );
        let flood = (0..=MAX_PLUGIN_TOOLS)
            .map(|index| plugin_tool(&format!("p__t{index}"), object.clone()));
        assert!(plugin_tool_entries(flood.collect()).is_err());
    }

    #[test]
    fn rejects_relative_paths() {
        assert!(absolute_path("repo", "repo_path").is_err());
        // `/Users/me` has no drive letter, so Windows reads it as relative.
        let absolute = if cfg!(windows) { r"C:\Users\me\repo" } else { "/Users/me/repo" };
        assert_eq!(absolute_path(&format!(" {absolute} "), "repo_path").unwrap(), absolute);
    }

    #[test]
    fn rejects_empty_prompts() {
        assert!(prompt_of("  ".into()).is_err());
    }

    #[test]
    fn defaults_the_engine_to_claude() {
        assert_eq!(engine_of(None), "claude");
        assert_eq!(engine_of(Some(" ".into())), "claude");
        assert_eq!(engine_of(Some("codex".into())), "codex");
    }
}
