use super::catalog::{catalog_entry, snapshots_for, validate_new_key};
use super::{AuthListResult, AuthStoreInfo};
use serde_json::Value;
use std::path::PathBuf;

// ── omp: agent.db auth_credentials ──────────────────────────────────────────
//
// omp's credential store: rows (provider, credential_type, data JSON,
// identity_key, disabled_cause, …); api_key data is `{"key":"…"}`. Triggers
// installed by omp bump `auth_change_revision` on every INSERT/UPDATE/DELETE,
// and live omp instances watch `PRAGMA data_version`, so direct writes are
// picked up without a restart. WAL mode permits the concurrent access.

pub(super) fn omp_connect(
    agent: &std::path::Path,
    read_only: bool,
) -> Result<(rusqlite::Connection, PathBuf), String> {
    let path = agent.join("agent.db");
    if read_only && !path.exists() {
        return Err("[PI_FAMILY_AUTH_DB_MISSING] agent.db does not exist yet".to_string());
    }
    let conn = if read_only {
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    } else {
        rusqlite::Connection::open(&path)
    }
    .map_err(|error| format!("[PI_FAMILY_AUTH_DB] open {}: {error}", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| format!("[PI_FAMILY_AUTH_DB] busy_timeout: {error}"))?;
    let has_table: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'auth_credentials'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count > 0)
        .map_err(|error| format!("[PI_FAMILY_AUTH_DB] schema probe: {error}"))?;
    if !has_table {
        return Err(
            "[PI_FAMILY_AUTH_DB_SCHEMA] auth_credentials table missing — run omp once to initialize its store"
                .to_string(),
        );
    }
    Ok((conn, path))
}

pub(super) fn omp_list(agent: &std::path::Path) -> Result<AuthListResult, String> {
    let path = agent.join("agent.db");
    let exists = path.exists();
    if !exists {
        return Ok(AuthListResult {
            store: AuthStoreInfo {
                path: path.to_string_lossy().to_string(),
                kind: "sqlite".to_string(),
                exists: false,
            },
            providers: snapshots_for(|_| None),
            oauth_providers: Vec::new(),
        });
    }
    let (conn, path) = omp_connect(agent, true)?;
    let mut stmt = conn
        .prepare("SELECT provider, credential_type, data FROM auth_credentials WHERE disabled_cause IS NULL")
        .map_err(|error| format!("[PI_FAMILY_AUTH_DB] query: {error}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|error| format!("[PI_FAMILY_AUTH_DB] read credentials: {error}"))?;

    let mut keys: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut oauth_providers = Vec::new();
    for row in rows {
        let (provider, credential_type, data) =
            row.map_err(|error| format!("[PI_FAMILY_AUTH_DB] row: {error}"))?;
        match credential_type.as_str() {
            "api_key" => {
                if let Some(key) = serde_json::from_str::<Value>(&data)
                    .ok()
                    .and_then(|v| v.get("key").and_then(Value::as_str).map(str::to_string))
                {
                    keys.entry(provider).or_insert(key);
                }
            }
            "oauth" => {
                if !oauth_providers.contains(&provider) {
                    oauth_providers.push(provider);
                }
            }
            _ => {}
        }
    }

    Ok(AuthListResult {
        store: AuthStoreInfo {
            path: path.to_string_lossy().to_string(),
            kind: "sqlite".to_string(),
            exists: true,
        },
        providers: snapshots_for(|id| keys.get(id).cloned()),
        oauth_providers,
    })
}

pub(super) fn omp_set_api_key(
    agent: &std::path::Path,
    provider_id: &str,
    key: &str,
) -> Result<(), String> {
    let key = validate_new_key(provider_id, key)?;
    let (mut conn, _) = omp_connect(agent, false)?;
    // A failed replacement must roll back the old key and revision triggers.
    let tx = conn
        .transaction()
        .map_err(|error| format!("[PI_FAMILY_AUTH_DB] begin replacement: {error}"))?;
    let data = serde_json::json!({ "key": key }).to_string();
    tx.execute(
        "DELETE FROM auth_credentials WHERE provider = ?1 AND credential_type = 'api_key'",
        [provider_id],
    )
    .map_err(|error| format!("[PI_FAMILY_AUTH_DB] replace key: {error}"))?;
    tx.execute(
        "INSERT INTO auth_credentials (provider, credential_type, data, identity_key) VALUES (?1, 'api_key', ?2, NULL)",
        rusqlite::params![provider_id, data],
    )
    .map_err(|error| format!("[PI_FAMILY_AUTH_DB] insert key: {error}"))?;
    tx.commit()
        .map_err(|error| format!("[PI_FAMILY_AUTH_DB] commit replacement: {error}"))
}

pub(super) fn omp_delete_credential(
    agent: &std::path::Path,
    provider_id: &str,
) -> Result<(), String> {
    catalog_entry(provider_id).ok_or_else(|| {
        format!("[PI_FAMILY_AUTH_UNKNOWN_PROVIDER] unknown provider: {provider_id}")
    })?;
    let path = agent.join("agent.db");
    if !path.exists() {
        return Ok(()); // nothing to delete
    }
    let (conn, _) = omp_connect(agent, false)?;
    let api_keys: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM auth_credentials WHERE provider = ?1 AND credential_type = 'api_key'",
            [provider_id],
            |row| row.get(0),
        )
        .map_err(|error| format!("[PI_FAMILY_AUTH_DB] count: {error}"))?;
    if api_keys == 0 {
        let oauth: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM auth_credentials WHERE provider = ?1 AND credential_type = 'oauth'",
                [provider_id],
                |row| row.get(0),
            )
            .map_err(|error| format!("[PI_FAMILY_AUTH_DB] count: {error}"))?;
        if oauth > 0 {
            return Err(format!(
                "[PI_FAMILY_AUTH_OAUTH_MANAGED] {provider_id} is an OAuth credential managed by omp itself; run `omp auth-broker logout {provider_id}` in a terminal"
            ));
        }
        return Ok(());
    }
    conn.execute(
        "DELETE FROM auth_credentials WHERE provider = ?1 AND credential_type = 'api_key'",
        [provider_id],
    )
    .map_err(|error| format!("[PI_FAMILY_AUTH_DB] delete: {error}"))?;
    Ok(())
}
