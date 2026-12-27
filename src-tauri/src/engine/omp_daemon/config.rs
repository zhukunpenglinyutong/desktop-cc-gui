use super::*;

use sha2::Digest as _;
pub(super) fn omp_user_on_demand_names() -> Vec<String> {
    let modes = match crate::settings::read_settings() {
        Ok(settings) if !settings.mcp_launch_modes.is_empty() => settings.mcp_launch_modes,
        _ => return Vec::new(),
    };
    let mut names: Vec<String> = modes
        .into_iter()
        .filter(|(k, v)| k.starts_with("omp_user:") && v == crate::mcp::launch::ON_DEMAND)
        .filter_map(|(k, _)| k.strip_prefix("omp_user:").map(str::to_string))
        .collect();
    names.sort();
    names
}

pub(super) fn current_proxy_env() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for key in PROXY_ENV_KEYS {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                map.insert(key.to_string(), value);
            }
        }
    }
    map
}

pub(super) fn omp_config_stamps() -> Vec<Option<FileStamp>> {
    let Ok(dir) = crate::engine::pi_family_auth::agent_dir("omp") else {
        return vec![None; CONFIG_STAMP_FILES.len()];
    };
    CONFIG_STAMP_FILES
        .iter()
        .map(|name| file_stamp(&dir.join(name)))
        .collect()
}

pub(super) fn file_stamp(path: &Path) -> Option<FileStamp> {
    const MAX_STAMP_BYTES: u64 = 4 * 1024 * 1024;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_STAMP_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map(|index| index + 1)
        .unwrap_or(0);
    let mut hasher = sha2::Sha256::new();
    hasher.update(&bytes[..end]);
    Some(hasher.finalize().into())
}

/// Whether the transcript's last entry is the assistant line OMP writes for
/// a cancelled prompt. `stopReason` sits near the end of that line, so the
/// file's tail is enough; JSON escaping keeps message text from matching.
pub(super) fn ends_with_aborted_entry(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL_BYTES: u64 = 4096;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return false;
    };
    let mut tail = Vec::new();
    if file
        .seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))
        .is_err()
        || file.read_to_end(&mut tail).is_err()
    {
        return false;
    }
    let tail = String::from_utf8_lossy(&tail);
    let last = tail.trim_end().rsplit('\n').next().unwrap_or_default();
    last.contains(r#""stopReason":"aborted""#)
}

pub(super) fn session_file_stamp(path: &Path) -> Option<SessionFileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

/// Read user-level `~/.omp/agent/mcp.json` and translate enabled servers into
/// ACP `mcpServers` entries (`session/new` and `session/resume`). OMP's ACP
/// mode hardcodes `enableMCP: false` internally and relies on the client to
/// supply MCP servers per session. Intentionally reads ONLY the user's own
/// config — never workspace `.omp/mcp.json` (untrusted repository content).
/// Servers marked `onDemand` under `omp_user:<name>` are wrapped through
/// `ccgui-next --mcp-lazy --` directly, without writing workspace `.omp/mcp.json`.
pub(super) fn load_user_omp_mcp_servers() -> Vec<Value> {
    let Ok(dir) = crate::engine::pi_family_auth::agent_dir("omp") else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(dir.join("mcp.json")) else {
        return Vec::new();
    };
    let Ok(root) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let on_demand: std::collections::HashSet<String> =
        omp_user_on_demand_names().into_iter().collect();
    parse_omp_mcp_servers_with_lazy(&root, &on_demand, crate::mcp::lazy::wrap)
}

/// Convert an OMP `mcp.json` document into ACP `mcpServers` JSON entries
/// matching OMP's `#We` transport adapter (`stdio`, `http`, `sse`).
#[cfg(test)]
pub(crate) fn parse_omp_mcp_servers(root: &Value) -> Vec<Value> {
    let empty = std::collections::HashSet::new();
    parse_omp_mcp_servers_with_lazy(root, &empty, |cmd, args| {
        Ok((cmd.to_string(), args.to_vec()))
    })
}

pub(super) fn parse_omp_mcp_servers_with_lazy<F>(
    root: &Value,
    on_demand: &std::collections::HashSet<String>,
    wrap_lazy: F,
) -> Vec<Value>
where
    F: Fn(&str, &[String]) -> Result<(String, Vec<String>), String>,
{
    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    let disabled: std::collections::HashSet<&str> = root
        .get("disabledServers")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let enabled_only: Option<std::collections::HashSet<&str>> = root
        .get("enabledServers")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .map(|arr| arr.iter().filter_map(Value::as_str).collect());

    let mut out = Vec::new();
    for (name, raw_spec) in servers {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let Some(spec) = raw_spec.as_object() else {
            continue;
        };
        if disabled.contains(name) {
            continue;
        }
        if let Some(allow) = &enabled_only {
            if !allow.contains(name) {
                continue;
            }
        }
        if spec.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        if spec.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }

        if let Some(server) = translate_mcp_server(name, spec, on_demand, &wrap_lazy) {
            out.push(server);
        }
    }
    out
}

fn translate_mcp_server<F>(
    name: &str,
    spec: &Map<String, Value>,
    on_demand: &HashSet<String>,
    wrap_lazy: &F,
) -> Option<Value>
where
    F: Fn(&str, &[String]) -> Result<(String, Vec<String>), String>,
{
    let explicit_type = spec
        .get("type")
        .or_else(|| spec.get("transport"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    if let Some(command) = spec
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let raw_args: Vec<String> = spec
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let (final_cmd, final_args) = if on_demand.contains(name) {
            wrap_lazy(command, &raw_args).unwrap_or_else(|_| (command.to_string(), raw_args))
        } else {
            (command.to_string(), raw_args)
        };
        let args: Vec<Value> = final_args.into_iter().map(Value::String).collect();
        let env = kv_pairs_from_object(spec.get("env"));
        return Some(json!({
            "name": name,
            "command": final_cmd,
            "args": args,
            "env": env,
        }));
    }
    let Some(url) = spec
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return None;
    };
    let transport = match explicit_type.as_deref() {
        Some("sse") => "sse",
        Some("http" | "streamable-http" | "streamablehttp") | None => "http",
        _ => return None,
    };
    let headers = kv_pairs_from_object(spec.get("headers"));
    Some(json!({
        "name": name,
        "type": transport,
        "url": url,
        "headers": headers,
    }))
}

fn kv_pairs_from_object(value: Option<&Value>) -> Vec<Value> {
    let Some(map) = value.and_then(Value::as_object) else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(k, v)| {
            let val = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => return None,
            };
            Some(json!({ "name": k, "value": val }))
        })
        .collect()
}
