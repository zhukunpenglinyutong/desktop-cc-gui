use super::{atomic_write, settings_write_lock};
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

/// One-time import of the legacy app's sidebar groups. Group definitions
/// merge into our settings.json (matched by name; unseen legacy groups keep
/// their id and relative order, appended after existing entries), and each
/// already-imported workspace row picks up its legacy `settings.groupId`.
/// Valid assignments the user already made in the new app win.
/// Any `workspaceGroupAssignments` written by interim builds is
/// absorbed into the workspaces table and the obsolete key stripped. Guarded
/// by a db meta flag; a fresh machine just records the flag.
pub fn import_legacy_groups_once(db: &crate::db::Db) -> Result<(), String> {
    {
        let conn = db.0.lock();
        let done = conn
            .query_row(
                "SELECT value FROM meta WHERE key='legacy_groups_import_v1'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if done.is_some() {
            return Ok(());
        }
    }
    {
        // Raw read-modify-write of settings.json: same write lock as every
        // other writer, so a concurrent persist cannot be overwritten.
        let _guard = settings_write_lock();
        import_legacy_groups_from(
            db,
            &crate::paths::settings_path(),
            &crate::paths::legacy_settings_path(),
            &crate::paths::legacy_workspaces_path(),
        )?;
    }
    let conn = db.0.lock();
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('legacy_groups_import_v1', '1')",
        [],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

// Missing files are normal on first launch. A failed read must not replace
// existing settings with defaults or mark an incomplete import as finished.
fn read_source(path: &Path, allow_blank: bool) -> Result<Option<Value>, String> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    if allow_blank && content.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&content)
        .map(Some)
        .map_err(|e| format!("parse {}: {e}", path.display()))
}

fn read_group_settings(path: &Path, allow_blank: bool) -> Result<Value, String> {
    let root = read_source(path, allow_blank)?.unwrap_or_else(|| serde_json::json!({}));
    if !root.is_object()
        || root
            .get("workspaceGroups")
            .is_some_and(|v| !v.is_array() && !v.is_null())
    {
        return Err(format!("{}: invalid group settings", path.display()));
    }
    Ok(root)
}

pub(super) fn import_legacy_groups_from(
    db: &crate::db::Db,
    settings_path: &Path,
    legacy_settings_path: &Path,
    legacy_workspaces_path: &Path,
) -> Result<(), String> {
    // Read and validate every source before changing either destination.
    // read_settings also treats a blank current file as defaults.
    let mut root = read_group_settings(settings_path, true)?;
    let legacy = read_group_settings(legacy_settings_path, false)?;
    let workspaces =
        read_source(legacy_workspaces_path, false)?.unwrap_or_else(|| Value::Array(vec![]));
    let rows = workspaces.as_array().ok_or_else(|| {
        format!(
            "{}: expected a workspace list",
            legacy_workspaces_path.display()
        )
    })?;
    let legacy_groups = legacy.get("workspaceGroups").and_then(Value::as_array);

    let mut groups: Vec<Value> = root
        .get("workspaceGroups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let original_count = groups.len();
    let id_map = merge_groups(&mut groups, legacy_groups.map_or(&[], Vec::as_slice));
    let groups_added = groups.len() != original_count;

    let valid_ids: std::collections::HashSet<String> = groups
        .iter()
        .filter_map(|g| g.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    // Interim builds stored assignments in settings.json; move them onto the
    // workspace rows (they reference workspace ids directly) and drop the key.
    let stale: Vec<(String, String)> = root
        .get("workspaceGroupAssignments")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(ws_id, gid)| {
                    gid.as_str()
                        .filter(|g| valid_ids.contains(*g))
                        .map(|g| (ws_id.clone(), g.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();

    // Legacy workspaces.json is a bare array; path is the join key because a
    // path conflict during the workspace import keeps the new-app row id.
    let legacy_assignments: Vec<LegacyAssignment> = rows
        .iter()
        .filter_map(|w| {
            let path = w.get("path").and_then(Value::as_str)?.trim();
            let gid = w.pointer("/settings/groupId").and_then(Value::as_str)?;
            let new_gid = id_map
                .get(gid)
                .cloned()
                .or_else(|| valid_ids.contains(gid).then(|| gid.to_string()))?;
            (!path.is_empty()).then(|| LegacyAssignment {
                path,
                group: new_gid,
                obsolete: (!valid_ids.contains(gid)).then_some(gid),
            })
        })
        .collect();

    if !groups.is_empty() || root.get("workspaceGroups").is_some() {
        root["workspaceGroups"] = Value::Array(groups);
    }
    // Publish new definitions first, but retain the only copy of the interim
    // assignments until SQLite commits. Retrying either side is idempotent:
    // names deduplicate groups and the UPDATEs retain valid assignments.
    if groups_added {
        save_groups(settings_path, &root)?;
    }
    apply_assignments(&db.0.lock(), &stale, &legacy_assignments)?;
    if root
        .as_object_mut()
        .and_then(|m| m.remove("workspaceGroupAssignments"))
        .is_some()
    {
        save_groups(settings_path, &root)?;
    }
    Ok(())
}

fn save_groups(path: &std::path::Path, settings: &Value) -> Result<(), String> {
    let content = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    atomic_write(path, &content)
}

fn merge_groups(groups: &mut Vec<Value>, legacy_groups: &[Value]) -> HashMap<String, String> {
    let mut next_sort = groups
        .iter()
        .filter_map(|g| g.get("sortOrder").and_then(Value::as_i64))
        .max()
        .map(|m| m + 1)
        .unwrap_or(0);
    // Legacy group id -> our group id; a name collision adopts the existing
    // group's id so legacy assignments still resolve.
    let mut id_map: HashMap<String, String> = HashMap::new();
    for legacy in legacy_groups {
        let Some(name) = legacy
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.trim().is_empty())
        else {
            continue;
        };
        let legacy_id = legacy.get("id").and_then(Value::as_str).unwrap_or("");
        if let Some(existing) = groups
            .iter()
            .find(|g| g.get("name").and_then(Value::as_str) == Some(name))
        {
            if !legacy_id.is_empty() {
                if let Some(new_id) = existing.get("id").and_then(Value::as_str) {
                    id_map.insert(legacy_id.to_string(), new_id.to_string());
                }
            }
            continue;
        }
        let new_id = if legacy_id.is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            legacy_id.to_string()
        };
        if !legacy_id.is_empty() {
            id_map.insert(legacy_id.to_string(), new_id.clone());
        }
        groups.push(serde_json::json!({
            "id": new_id,
            "name": name,
            "sortOrder": next_sort,
            "copiesFolder": legacy.get("copiesFolder").cloned().unwrap_or(Value::Null),
        }));
        next_sort += 1;
    }
    id_map
}

struct LegacyAssignment<'a> {
    path: &'a str,
    group: String,
    obsolete: Option<&'a str>,
}

fn apply_assignments(
    conn: &rusqlite::Connection,
    stale: &[(String, String)],
    legacy_assignments: &[LegacyAssignment<'_>],
) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    // Workspace import runs first and may already have stored the old ID.
    // A same-name merge retires it only if no existing group still owns it.
    for assignment in legacy_assignments {
        if let Some(obsolete) = assignment.obsolete {
            tx.execute(
                "UPDATE workspaces SET group_id=NULL WHERE path=?1 AND group_id=?2",
                rusqlite::params![assignment.path, obsolete],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    // New-app explicit assignments first; legacy only fills what is still
    // ungrouped.
    for (ws_id, gid) in stale {
        tx.execute(
            "UPDATE workspaces SET group_id=?2 WHERE id=?1 AND group_id IS NULL",
            rusqlite::params![ws_id, gid],
        )
        .map_err(|e| e.to_string())?;
    }
    for assignment in legacy_assignments {
        tx.execute(
            "UPDATE workspaces SET group_id=?2 WHERE path=?1 AND group_id IS NULL",
            rusqlite::params![assignment.path, assignment.group],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}
