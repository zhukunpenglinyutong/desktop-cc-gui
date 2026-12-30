//! Pi stores all providers in one JSON object. Serialize the entire
//! read-modify-write, including deletes, across in-process callers.

use super::catalog::{catalog_entry, snapshots_for, validate_new_key};
use super::{atomic_write_private, AuthListResult, AuthStoreInfo};
use serde_json::{Map, Value};

static AUTH_WRITE: parking_lot::Mutex<()> = parking_lot::const_mutex(());

/// Read auth.json into a JSON object map.
/// - Missing file → `Ok(None)`.
/// - Corrupted JSON / non-object root → `Err` (fail-closed; never overwritten).
fn read_auth_map(path: &std::path::Path) -> Result<Option<Map<String, Value>>, String> {
    match std::fs::read_to_string(path) {
        Ok(content) => {
            let value: Value = serde_json::from_str(&content).map_err(|error| {
                format!(
                    "[PI_FAMILY_AUTH_CORRUPTED] {} is not valid JSON: {error}",
                    path.display()
                )
            })?;
            match value {
                Value::Object(map) => Ok(Some(map)),
                _ => Err(format!(
                    "[PI_FAMILY_AUTH_CORRUPTED] {} root must be a JSON object",
                    path.display()
                )),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "[PI_FAMILY_AUTH_READ] read {}: {error}",
            path.display()
        )),
    }
}

fn write_auth_map(path: &std::path::Path, map: &Map<String, Value>) -> Result<(), String> {
    let content = serde_json::to_string_pretty(&Value::Object(map.clone()))
        .map_err(|error| format!("[PI_FAMILY_AUTH_WRITE] serialize: {error}"))?;
    atomic_write_private(path, &format!("{content}\n"))
}

pub(super) fn pi_list(agent: &std::path::Path) -> Result<AuthListResult, String> {
    let path = agent.join("auth.json");
    let map = read_auth_map(&path)?;
    let exists = map.is_some();
    let map = map.unwrap_or_default();

    let oauth_providers = map
        .iter()
        .filter(|(_, item)| item.get("type").and_then(Value::as_str) == Some("oauth"))
        .map(|(id, _)| id.clone())
        .collect();

    Ok(AuthListResult {
        store: AuthStoreInfo {
            path: path.to_string_lossy().to_string(),
            kind: "authJson".to_string(),
            exists,
        },
        providers: snapshots_for(|id| {
            map.get(id)
                .filter(|item| item.get("type").and_then(Value::as_str) == Some("api_key"))
                .and_then(|item| item.get("key"))
                .and_then(Value::as_str)
                .map(str::to_string)
        }),
        oauth_providers,
    })
}

fn ensure_not_oauth(map: &Map<String, Value>, provider_id: &str) -> Result<(), String> {
    if let Some(entry) = map.get(provider_id) {
        let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
        if entry_type == "oauth" {
            return Err(format!(
                "[PI_FAMILY_AUTH_OAUTH_MANAGED] {provider_id} is an OAuth credential managed by pi itself; run `pi /logout` in a terminal"
            ));
        }
    }
    Ok(())
}

pub(super) fn pi_set_api_key(
    agent: &std::path::Path,
    provider_id: &str,
    key: &str,
) -> Result<(), String> {
    let key = validate_new_key(provider_id, key)?;
    let path = agent.join("auth.json");
    let _guard = AUTH_WRITE.lock();
    let mut map = read_auth_map(&path)?.unwrap_or_default();
    ensure_not_oauth(&map, provider_id)?;
    let mut credential = Map::new();
    credential.insert("type".to_string(), Value::String("api_key".to_string()));
    credential.insert("key".to_string(), Value::String(key));
    map.insert(provider_id.to_string(), Value::Object(credential));
    write_auth_map(&path, &map)
}

pub(super) fn pi_delete_credential(
    agent: &std::path::Path,
    provider_id: &str,
) -> Result<(), String> {
    catalog_entry(provider_id).ok_or_else(|| {
        format!("[PI_FAMILY_AUTH_UNKNOWN_PROVIDER] unknown provider: {provider_id}")
    })?;
    let path = agent.join("auth.json");
    let _guard = AUTH_WRITE.lock();
    let mut map = match read_auth_map(&path)? {
        Some(map) => map,
        None => return Ok(()), // nothing to delete
    };
    ensure_not_oauth(&map, provider_id)?;
    map.remove(provider_id);
    write_auth_map(&path, &map)
}
