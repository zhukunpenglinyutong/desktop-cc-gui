use super::Db;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::Value;
use std::collections::HashSet;

/// One-time import of the legacy desktop-cc-gui workspace list
/// (`paths::legacy_workspaces_path`): old users open the upgrade and find
/// their sidebar intact. Rows already registered (same path) only adopt the
/// legacy order; new paths are inserted with their legacy id/name. Guarded
/// by a meta flag so a workspace removed in the new app is never
/// resurrected on the next launch.
pub fn import_legacy_workspaces_once(db: &Db) -> Result<(), String> {
    import_legacy_workspaces_from(db, &crate::paths::legacy_workspaces_path())
}

pub(super) fn import_legacy_workspaces_from(db: &Db, path: &std::path::Path) -> Result<(), String> {
    let conn = db.0.lock();
    let done = conn
        .query_row(
            "SELECT value FROM meta WHERE key='legacy_workspaces_import_v1'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if done.is_some() {
        return Ok(());
    }

    let legacy = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {
            let content = std::fs::read_to_string(path)
                .map_err(|e| format!("read {}: {e}", path.display()))?;
            let legacy: Vec<serde_json::Value> = serde_json::from_str(&content)
                .map_err(|e| format!("parse {}: {e}", path.display()))?;
            Some(legacy)
        }
        Ok(_) => return Err(format!("not a workspace file: {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };

    // The marker and the imported rows describe one state. If either write
    // fails, the next launch must retry against the original workspace list.
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    if let Some(entries) = legacy {
        let mut order = SidebarOrder::default();
        order.parents(&tx, &entries)?;
        order.children(&tx, &entries)?;
        order.remaining(&tx)?;
    }
    // Flag set even without a legacy file (fresh machine): never re-probe.
    tx.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('legacy_workspaces_import_v1', '1')",
        [],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

fn legacy_identity<'a>(w: &'a Value, path: &'a str) -> (String, &'a str) {
    let name = w
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| path.rsplit('/').next().unwrap_or(path));
    let id = w
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    (id, name)
}

#[derive(Default)]
struct SidebarOrder {
    index: i64,
    imported_paths: HashSet<String>,
}

impl SidebarOrder {
    fn parents(&mut self, tx: &Transaction<'_>, legacy: &[Value]) -> Result<(), String> {
        // Sidebar order: ungrouped workspaces first (file order), then each
        // group with its internal sortOrder. Worktree children (parentId)
        // import after their parents, once the parent's db id is known.
        let mut entries: Vec<(usize, &serde_json::Value)> = legacy
            .iter()
            .enumerate()
            .filter(|(_, w)| {
                w.get("parentId").and_then(|v| v.as_str()).is_none()
                    && w.get("path")
                        .and_then(|v| v.as_str())
                        .is_some_and(|p| !p.trim().is_empty())
            })
            .collect();
        entries.sort_by_key(|(i, w)| {
            let group = w
                .pointer("/settings/groupId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let sort = w
                .pointer("/settings/sortOrder")
                .and_then(|v| v.as_i64())
                .unwrap_or(i64::MAX);
            (u8::from(!group.is_empty()), group.to_string(), sort, *i)
        });

        for (_, w) in &entries {
            let path = w.get("path").and_then(|v| v.as_str()).unwrap_or("").trim();
            let (id, name) = legacy_identity(w, path);
            // Group assignment rides along with the row (legacy
            // `settings.groupId`); a conflict keeps any assignment the user
            // already made in the new app.
            let group_id = w
                .pointer("/settings/groupId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty());
            tx.execute(
                    "INSERT INTO workspaces(id, path, name, sort_order, group_id) VALUES(?1,?2,?3,?4,?5)
                     ON CONFLICT(path) DO UPDATE SET sort_order=excluded.sort_order,
                        group_id=COALESCE(workspaces.group_id, excluded.group_id)",
                    rusqlite::params![id, path, name, self.index, group_id],
                )
                .map_err(|e| e.to_string())?;
            self.imported_paths.insert(path.to_string());
            self.index += 1;
        }
        Ok(())
    }

    // Worktree children (legacy kind:"worktree" + parentId). A child is
    // imported only when its parent made it into the db — resolved
    // parentId → parent's legacy row → path → db row (which may carry a
    // pre-existing new-app id after an ON CONFLICT keep) — and the
    // directory still exists on disk (stale worktree checkouts are
    // common; the parent rows above import unconditionally by design).
    fn children(&mut self, tx: &Transaction<'_>, legacy: &[Value]) -> Result<(), String> {
        let mut id_stmt = tx
            .prepare("SELECT id, path FROM workspaces")
            .map_err(|e| e.to_string())?;
        let path_to_id: std::collections::HashMap<String, String> = id_stmt
            .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(0)?)))
            .map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<_>>()
            .map_err(|e| e.to_string())?;
        drop(id_stmt);
        for w in legacy {
            let Some(parent_legacy_id) = w.get("parentId").and_then(|v| v.as_str()) else {
                continue;
            };
            let path = w.get("path").and_then(|v| v.as_str()).unwrap_or("").trim();
            if path.is_empty() {
                continue;
            }
            let parent_path = legacy
                .iter()
                .find(|p| p.get("id").and_then(|v| v.as_str()) == Some(parent_legacy_id))
                .and_then(|p| p.get("path").and_then(|v| v.as_str()))
                .map(str::trim);
            let Some(parent_db_id) = parent_path.and_then(|p| path_to_id.get(p)) else {
                eprintln!(
                    "[db] legacy import: worktree child {path} skipped (parent {parent_legacy_id} not imported)"
                );
                continue;
            };
            if !std::path::Path::new(path).is_dir() {
                eprintln!("[db] legacy import: worktree child {path} skipped (directory gone)");
                continue;
            }
            let (id, name) = legacy_identity(w, path);
            tx.execute(
                "INSERT INTO workspaces(id, path, name, sort_order, kind, parent_id)
                     VALUES(?1,?2,?3,?4,'worktree',?5)
                     ON CONFLICT(path) DO UPDATE SET
                        kind=COALESCE(workspaces.kind, excluded.kind),
                        parent_id=COALESCE(workspaces.parent_id, excluded.parent_id)",
                rusqlite::params![id, path, name, self.index, parent_db_id],
            )
            .map_err(|e| e.to_string())?;
            self.imported_paths.insert(path.to_string());
            self.index += 1;
        }
        Ok(())
    }

    fn remaining(&mut self, tx: &Transaction<'_>) -> Result<(), String> {
        // Rows the legacy list doesn't know (added in the new app before the
        // upgrade) keep their relative order, appended after the import.
        let mut stmt = tx
            .prepare(
                "SELECT id, path FROM workspaces
                 ORDER BY sort_order IS NULL, sort_order, COALESCE(last_opened_at, 0) DESC",
            )
            .map_err(|e| e.to_string())?;
        let remaining: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<_>>()
            .map_err(|e| e.to_string())?;
        drop(stmt);
        for (id, row_path) in remaining {
            if self.imported_paths.contains(&row_path) {
                continue;
            }
            tx.execute(
                "UPDATE workspaces SET sort_order=?2 WHERE id=?1",
                rusqlite::params![id, self.index],
            )
            .map_err(|e| e.to_string())?;
            self.index += 1;
        }
        Ok(())
    }
}
