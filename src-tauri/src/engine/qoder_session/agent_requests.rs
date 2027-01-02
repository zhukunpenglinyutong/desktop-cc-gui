use super::{
    jsonrpc_error_response, jsonrpc_result_response, JSONRPC_INVALID_PARAMS,
    JSONRPC_METHOD_NOT_FOUND,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

// ==================== agent-initiated requests ====================

/// Headless permission policy: pick the first allow* option (bypassPermissions
/// mode means the CLI should not ask; when it still does, blocking forever
/// is worse than allowing).
pub(crate) fn permission_auto_answer(params: &Value) -> Result<Value, String> {
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .ok_or_else(|| "session/request_permission missing options".to_string())?;
    let option = options.iter().find(|option| {
        option
            .get("kind")
            .and_then(Value::as_str)
            .map(|kind| kind.to_ascii_lowercase().starts_with("allow"))
            .unwrap_or(false)
    });
    let option_id = option
        .and_then(|option| {
            option
                .get("optionId")
                .or_else(|| option.get("option_id"))
                .or_else(|| option.get("id"))
                .and_then(Value::as_str)
        })
        .ok_or_else(|| "session/request_permission has no allow* option".to_string())?;
    Ok(json!({
        "outcome": {
            "outcome": "selected",
            "optionId": option_id,
        }
    }))
}

/// Confine an agent-requested path to the workspace root; the fs capability
/// this client advertises must never read or write outside it.
#[cfg(test)]
pub(crate) fn confine_path_to_workspace(
    workspace_root: &Path,
    requested: &str,
    for_write: bool,
) -> Result<PathBuf, String> {
    confine_path_to_roots(workspace_root, &[], requested, for_write)
}

/// Confine an agent-requested path to the primary workspace root or any
/// explicitly granted additional directory root. Relative paths always resolve
/// against `workspace_root`; canonicalization checks prevent symlink or `..`
/// escapes outside the granted roots.
pub(crate) fn confine_path_to_roots(
    workspace_root: &Path,
    additional_roots: &[PathBuf],
    requested: &str,
    for_write: bool,
) -> Result<PathBuf, String> {
    let requested = requested.trim();
    if requested.is_empty() {
        return Err("empty path".to_string());
    }
    let candidate = PathBuf::from(requested);
    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        workspace_root.join(candidate)
    };
    let canonical_root = |root: &Path| {
        std::fs::canonicalize(root).unwrap_or_else(|_| {
            if root.is_absolute() {
                root.to_path_buf()
            } else {
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(root)
            }
        })
    };
    let primary_root = canonical_root(workspace_root);
    let mut allowed = Vec::with_capacity(1 + additional_roots.len());
    allowed.push(primary_root.clone());
    for extra in additional_roots {
        if extra.is_dir() {
            allowed.push(canonical_root(extra));
        }
    }
    let resolved = if for_write && !absolute.exists() {
        // Canonicalize the nearest EXISTING ancestor, then re-append the
        // remainder: the immediate parent may not exist yet either, and a
        // raw join compares a symlinked ancestor (macOS /var → /private/var)
        // against the canonical root and falsely rejects in-workspace writes.
        let mut ancestor = absolute.as_path();
        let mut remainder = Vec::new();
        loop {
            let Some(parent) = ancestor.parent() else {
                break absolute.clone();
            };
            remainder.push(
                ancestor
                    .file_name()
                    .ok_or_else(|| "invalid path".to_string())?,
            );
            if parent.exists() {
                let mut resolved =
                    std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
                for component in remainder.iter().rev() {
                    resolved.push(component);
                }
                break resolved;
            }
            ancestor = parent;
        }
    } else {
        std::fs::canonicalize(&absolute).unwrap_or(absolute.clone())
    };
    if allowed
        .iter()
        .any(|root| resolved == *root || resolved.starts_with(root))
    {
        Ok(resolved)
    } else if additional_roots.is_empty() {
        Err(format!(
            "path '{}' escapes workspace root '{}'",
            requested,
            primary_root.display()
        ))
    } else {
        Err(format!(
            "path '{}' escapes workspace root '{}' and granted directories",
            requested,
            primary_root.display()
        ))
    }
}

#[cfg(test)]
pub(crate) fn handle_fs_read(workspace_root: &Path, params: &Value) -> Result<Value, String> {
    handle_fs_read_with_roots(workspace_root, &[], params)
}

pub(crate) fn handle_fs_read_with_roots(
    workspace_root: &Path,
    additional_roots: &[PathBuf],
    params: &Value,
) -> Result<Value, String> {
    let path = params
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "fs/read_text_file missing path".to_string())?;
    let confined = confine_path_to_roots(workspace_root, additional_roots, path, false)?;
    let content = std::fs::read_to_string(&confined).map_err(|error| error.to_string())?;
    Ok(json!({ "content": content }))
}

#[cfg(test)]
pub(crate) fn handle_fs_write(workspace_root: &Path, params: &Value) -> Result<Value, String> {
    handle_fs_write_with_roots(workspace_root, &[], params)
}

pub(crate) fn handle_fs_write_with_roots(
    workspace_root: &Path,
    additional_roots: &[PathBuf],
    params: &Value,
) -> Result<Value, String> {
    let path = params
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "fs/write_text_file missing path".to_string())?;
    let content = params
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| "fs/write_text_file missing content".to_string())?;
    let confined = confine_path_to_roots(workspace_root, additional_roots, path, true)?;
    if let Some(parent) = confined.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(&confined, content).map_err(|error| error.to_string())?;
    Ok(json!({}))
}

pub(crate) fn answer_agent_request(
    workspace_root: &Path,
    id: &Value,
    method: &str,
    params: &Value,
) -> Value {
    answer_agent_request_with_roots(workspace_root, &[], id, method, params)
}

pub(crate) fn answer_agent_request_with_roots(
    workspace_root: &Path,
    additional_roots: &[PathBuf],
    id: &Value,
    method: &str,
    params: &Value,
) -> Value {
    match method {
        "session/request_permission" => match permission_auto_answer(params) {
            Ok(result) => jsonrpc_result_response(id, result),
            Err(message) => jsonrpc_error_response(id, JSONRPC_INVALID_PARAMS, &message),
        },
        "fs/read_text_file" => match handle_fs_read_with_roots(workspace_root, additional_roots, params) {
            Ok(result) => jsonrpc_result_response(id, result),
            Err(message) => jsonrpc_error_response(id, JSONRPC_INVALID_PARAMS, &message),
        },
        "fs/write_text_file" => match handle_fs_write_with_roots(workspace_root, additional_roots, params) {
            Ok(result) => jsonrpc_result_response(id, result),
            Err(message) => jsonrpc_error_response(id, JSONRPC_INVALID_PARAMS, &message),
        },
        _ => jsonrpc_error_response(id, JSONRPC_METHOD_NOT_FOUND, "Method not found"),
    }
}
