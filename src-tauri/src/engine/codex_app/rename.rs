//! A user-initiated metadata change uses Codex's own writer for both SQLite
//! and legacy index formats. Never resume the thread or enter its workspace.

use super::{initialize_params, spawn_app_server, teardown, AppServer, RPC_HANDSHAKE_TIMEOUT};
use crate::engine::qoder_session::{jsonrpc_id_key, jsonrpc_notification, parse_acp_line, AcpLine};
use crate::engine::{codex, command_for_binary, engine_bin, read_line_capped, LineRead};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

pub(crate) async fn rename_codex_thread(
    home: &Path,
    session_id: &str,
    title: &str,
) -> Result<(), String> {
    let title = title.trim();
    if session_id.trim().is_empty() || title.is_empty() {
        return Err("Codex requires a thread id and non-empty name".into());
    }
    crate::config::ensure_engine_enabled("codex")?;
    let bin = engine_bin(&crate::settings::read_settings()?, "codex");
    run_rename(
        command_for_binary(&bin),
        &crate::paths::app_home(),
        home,
        session_id,
        title,
    )
    .await
}

async fn run_rename(
    mut command: Command,
    cwd: &Path,
    home: &Path,
    session_id: &str,
    title: &str,
) -> Result<(), String> {
    codex::app_server_subcommand(&mut command);
    // An inherited relative CODEX_HOME was resolved against the desktop
    // process's cwd during discovery. Keep it stable across the cwd change.
    let home = std::path::absolute(home).map_err(|e| format!("resolve Codex home: {e}"))?;
    command.env("CODEX_HOME", home);
    let mut spawned = spawn_app_server(&mut command, cwd)?;
    let server = &mut spawned.server;
    let outcome = timeout(RPC_HANDSHAKE_TIMEOUT, async {
        metadata_rpc(server, "initialize", initialize_params(false)).await?;
        server
            .write(&jsonrpc_notification("initialized", json!({})))
            .await?;
        metadata_rpc(
            server,
            "thread/name/set",
            json!({ "threadId": session_id, "name": title }),
        )
        .await
    })
    .await;

    // Close stdin so the CLI can finish its writes and exit normally. Keep
    // the regular process-tree teardown as a backstop for a stalled peer.
    server.stdin.lock().await.take();
    if !matches!(
        timeout(Duration::from_secs(1), spawned.child.wait()).await,
        Ok(Ok(_))
    ) {
        teardown(&mut spawned.child).await;
    }
    outcome.map_err(|_| "Codex rename timed out".to_string())?
}

// The turn pump handles approval requests, questions and tool execution.
// This connection only accepts metadata replies, never server requests.
async fn metadata_rpc(server: &mut AppServer, method: &str, params: Value) -> Result<(), String> {
    let key = server.request(method, params).await?;
    loop {
        let line = match read_line_capped(&mut server.stdout, &mut server.line_buf)
            .await
            .map_err(|e| format!("{method}: reading codex stdout: {e}"))?
        {
            LineRead::Line(line) => line,
            LineRead::Eof => return Err(format!("{method}: codex app-server closed stdout")),
            LineRead::TooLong => return Err(format!("{method}: oversized codex response")),
        };
        let Ok(value) = serde_json::from_slice(&line) else {
            continue;
        };
        match parse_acp_line(&value) {
            AcpLine::Response { id, error, result }
                if jsonrpc_id_key(&id).as_deref() == Some(&key) =>
            {
                if let Some(error) = error {
                    return Err(format!("{method} ({}): {}", error.code, error.message));
                }
                if !matches!(result, Some(Value::Object(_))) {
                    return Err(format!("{method}: invalid result from codex"));
                }
                return Ok(());
            }
            AcpLine::AgentRequest { .. } => {
                return Err(format!("{method}: unexpected server request"))
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A real stdio peer, with no Codex installation, account, or model call.
    // An early notification or another request's response must not mask failure.
    const PEER: &str = r#"
const assert = require('node:assert/strict');
const [mode, home, ...args] = process.argv.slice(1);
assert.equal(process.env.CODEX_HOME, home);
assert.deepEqual(args, ['-c', 'features.skill_mcp_dependency_install=false', 'app-server']);
const send = frame => process.stdout.write(JSON.stringify(frame) + '\n');
const expected = ['initialize', 'initialized', 'thread/name/set'];
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  assert.equal(method, expected.shift());
  if (method === 'initialize') return send({id, result:{}});
  if (method === 'initialized') return assert.equal(id, undefined);
  assert.deepEqual(params, {threadId:'thread-1', name:'中文😀 "$&|'});
  send({method:'thread/name/updated', params:{threadId:'thread-1', threadName:params.name}});
  send({id:id+1, result:{}});
  if (mode === 'reject') return send({id, error:{code:-32602, message:'bad name token=secret'}});
  if (mode === 'ask') return send({id, method:'item/commandExecution/requestApproval', params:{}});
  if (mode === 'malformed') return send({id});
  if (mode === 'exit') return process.exit(0);
  if (mode === 'ok') {
    send({id, result:{}});
    // Some CLIs finish flushing the legacy index after the response.
    process.stdin.once('end', () => {
      require('node:fs').writeFileSync(require('node:path').join(home, 'session_index.jsonl'),
        JSON.stringify({id:params.threadId, thread_name:params.name}) + '\n');
    });
  }
});
"#;

    async fn rename(mode: &str) -> Result<(), String> {
        let cwd = std::env::temp_dir();
        let home = cwd.join(format!("ccgui codex rename {}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&home).unwrap();
        let _guard = crate::engine::codex_read_only::StagedHomeGuard(vec![home.clone()]);
        let mut command = Command::new("node");
        command.args(["-e", PEER, "--", mode]).arg(&home);
        let name = "中文😀 \"$&|";
        run_rename(command, &cwd, &home, "thread-1", name).await?;
        let index = std::fs::read(home.join("session_index.jsonl")).unwrap();
        let row: Value = serde_json::from_slice(&index).unwrap();
        assert_eq!(row["thread_name"], name);
        Ok(())
    }

    #[tokio::test]
    async fn rename_uses_only_metadata_rpc_and_requires_matching_success() {
        rename("ok").await.unwrap();
        let rejected = rename("reject").await.unwrap_err();
        assert!(rejected.contains("-32602"), "{rejected}");
        assert!(!rejected.contains("secret"));
        assert!(rename("ask")
            .await
            .unwrap_err()
            .contains("unexpected server request"));
        assert!(rename("malformed")
            .await
            .unwrap_err()
            .contains("invalid result"));
        assert!(rename("exit").await.unwrap_err().contains("closed stdout"));
    }

    // The peer uses real OS pipes. Windows Tokio keeps a blocking read
    // active until teardown, which inhibits paused-clock auto-advance.
    #[tokio::test]
    async fn rename_deadline_bounds_unresponsive_app_server() {
        let error = timeout(
            RPC_HANDSHAKE_TIMEOUT + Duration::from_secs(10),
            rename("stall"),
        )
        .await
        .expect("rename did not tear down its child after the RPC deadline")
        .unwrap_err();
        assert!(error.contains("timed out"), "{error}");
    }
}
