use super::{
    acp_command, initialize_params, spawn_piped_acp, teardown, SpawnedAcp, RPC_HANDSHAKE_TIMEOUT,
};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::time::timeout;

/// Catalog probe budget: session/new in the temp dir skips the workspace
/// scan, so the whole handshake fits in seconds.
const MODEL_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const MODEL_PROBE_TOTAL: Duration = Duration::from_secs(20);

/// The catalog probe is a throwaway handshake in the temp dir, but qodercli
/// still loads the user's plugin MCP servers there (an unfinished OAuth among
/// them prints a prompt onto stdout). `session/new`'s `mcpServers: []` only
/// lists client-provided servers; `--strict-mcp-config` alone drops the CLI's
/// own and plugin servers (qodercli 1.1.28+). No inline `--mcp-config` JSON:
/// its quotes break `cmd /c` for a `.cmd` shim on a path with spaces.
/// Real turns keep the user's MCP servers.
pub(super) const MODEL_PROBE_MCP_ARGS: [&str; 1] = ["--strict-mcp-config"];

async fn spawn_acp(bin: &str, workspace: &Path, extra_args: &[&str]) -> Result<SpawnedAcp, String> {
    let mut command = acp_command(bin, extra_args);
    spawn_piped_acp(&mut command, bin, workspace)
}

// ==================== model catalog probe ====================

/// One availableModels entry from the session/new result.
pub(crate) struct QoderModelEntry {
    pub id: String,
    pub name: Option<String>,
    pub is_default: bool,
}

pub(crate) fn parse_models_from_session_new(result: &Value) -> Vec<QoderModelEntry> {
    let models_node = result.get("models").unwrap_or(result);
    let current = models_node
        .get("currentModelId")
        .or_else(|| models_node.get("current_model_id"))
        .and_then(Value::as_str);
    let mut models: Vec<QoderModelEntry> = models_node
        .get("availableModels")
        .or_else(|| models_node.get("available_models"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry
                .get("modelId")
                .or_else(|| entry.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())?
                .to_string();
            let name = entry
                .get("name")
                .or_else(|| entry.get("displayName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty() && *name != id)
                .map(str::to_string);
            let is_default = current == Some(id.as_str());
            Some(QoderModelEntry {
                id,
                name,
                is_default,
            })
        })
        .collect();
    if current.is_none() {
        if let Some(first) = models.first_mut() {
            first.is_default = true;
        }
    }
    models
}

/// Live ACP model catalog via a throwaway `qodercli --acp` handshake in the
/// temp dir (session/new scans the cwd — a real workspace could take 90s).
/// On-demand only (the model picker); failures degrade to an error so the
/// frontend keeps whatever catalog it already has.
pub(crate) async fn probe_models(bin: &str) -> Result<Vec<QoderModelEntry>, String> {
    if crate::engine::qoder::is_qoder_ide_launcher_bin(bin) {
        return Err(
            "qoderBin must point to qodercli, not the Qoder IDE launcher (`qoder`)".to_string(),
        );
    }
    let cwd = std::env::temp_dir();
    let killed = AtomicBool::new(false);
    let result = timeout(MODEL_PROBE_TOTAL, async {
        let mut spawned = spawn_acp(bin, &cwd, &MODEL_PROBE_MCP_ARGS).await?;
        let cwd_string = cwd.to_string_lossy().to_string();
        let result = async {
            spawned
                .acp
                .request(
                    "initialize",
                    initialize_params(),
                    RPC_HANDSHAKE_TIMEOUT,
                    &killed,
                    None,
                    &mut |_| {},
                )
                .await?;
            spawned
                .acp
                .request(
                    "session/new",
                    json!({ "cwd": cwd_string, "mcpServers": [] }),
                    MODEL_PROBE_TIMEOUT,
                    &killed,
                    None,
                    &mut |_| {},
                )
                .await
        }
        .await;
        teardown(&mut spawned.child).await;
        result
    })
    .await
    .map_err(|_| "Qoder 模型目录探测超时".to_string())??;
    Ok(parse_models_from_session_new(&result))
}
