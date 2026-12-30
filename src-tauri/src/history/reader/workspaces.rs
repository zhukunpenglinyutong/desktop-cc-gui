use super::*;

// ==================== Workspaces ====================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: String,
    pub path: String,
    pub name: String,
    pub last_opened_at: Option<i64>,
    pub sort_order: Option<i64>,
    pub pinned: bool,
    /// Sidebar group (工作区分组) this workspace belongs to; None = ungrouped.
    pub group_id: Option<String>,
    /// "worktree" = git worktree child hanging under its parent workspace
    /// row in the sidebar; None = ordinary workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Parent workspace id; only set when kind="worktree".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// The engine runs on a different host and cannot read local attachments.
    pub remote: bool,
    /// Opaque metadata forwarded from host-capability callers (plugin
    /// `workspaces.add`); transport adapters and plugins own its shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<serde_json::Value>,
}

pub(crate) fn list_workspaces_from(db: &crate::db::Db) -> Result<Vec<Workspace>, String> {
    query_rows(
        db,
        "SELECT id, path, name, last_opened_at, sort_order, group_id, kind, parent_id, meta, pinned FROM workspaces
         ORDER BY sort_order IS NULL, sort_order, COALESCE(last_opened_at, 0) DESC",
        |r| {
            let meta_json: Option<String> = r.get(8)?;
            let meta = meta_json.and_then(|text| serde_json::from_str(&text).ok());
            let remote = meta.as_ref().and_then(crate::engine::wsl_transport::from_workspace_meta).is_some();
            Ok(Workspace {
                id: r.get(0)?,
                path: r.get(1)?,
                name: r.get(2)?,
                last_opened_at: r.get(3)?,
                sort_order: r.get(4)?,
                pinned: r.get::<_, i64>(9)? != 0,
                group_id: r.get(5)?,
                kind: r.get(6)?,
                parent_id: r.get(7)?,
                remote,
                meta,
            })
        },
    )
}

#[tauri::command]
pub async fn list_workspaces(
    state: tauri::State<'_, crate::AppState>,
) -> Result<Vec<Workspace>, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || list_workspaces_from(&db))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn add_workspace(
    state: tauri::State<'_, crate::AppState>,
    path: String,
    meta: Option<serde_json::Value>,
    kind: Option<String>,
    parent_id: Option<String>,
) -> Result<Workspace, String> {
    // `wsl` meta steers engine traffic over ssh to a plugin-named host (出站
    // + 远程执行导向) — it must come through plugin_caps::plugin_add_workspace
    // where the manifest grant is checked server-side. This general command
    // serves trusted host UI only (a plugin bypassing the JS gate via direct
    // IPC would otherwise set it here).
    if let Some(m) = &meta {
        if m.as_object().is_some_and(|o| o.contains_key("wsl")) {
            return Err(
                "wsl meta requires plugin_add_workspace (host:workspace:remote grant)".to_string(),
            );
        }
    }
    // kind/parent_id shape checks: "worktree" requires an existing parent
    // row; an ordinary workspace must not carry a parent.
    match kind.as_deref() {
        None => {
            if parent_id.is_some() {
                return Err("parent_id requires kind=\"worktree\"".to_string());
            }
        }
        Some("worktree") => {
            parent_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "kind=\"worktree\" requires parent_id".to_string())?;
        }
        Some(other) => return Err(format!("unknown workspace kind: {other}")),
    }
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || {
        add_workspace_inner(&db, &sink, &path, meta, kind, parent_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Shared body of `add_workspace` / `plugin_caps::plugin_add_workspace`:
/// shape checks + upsert. Grant checks live in the callers.
pub(crate) fn add_workspace_inner(
    db: &Arc<crate::db::Db>,
    sink: &Arc<crate::event_sink::EventSink>,
    path: &str,
    meta: Option<serde_json::Value>,
    kind: Option<String>,
    parent_id: Option<String>,
) -> Result<Workspace, String> {
    // Creation already holds this lease and calls attach_worktree directly.
    // Local additions from the sidebar and plugins must serialize with removal too.
    let local = std::path::Path::new(path.trim());
    let _lease = (local.is_absolute() && !meta.as_ref().is_some_and(|m| m.get("wsl").is_some()))
        .then(|| crate::git_worktree::registration_lease(local))
        .transpose()?;
    let workspace = if let Some(parent) = parent_id {
        attach_worktree(db, path, meta, parent)?
    } else {
        upsert_workspace(db, path, meta, kind, None)?
    };
    crate::history::scanner::spawn_scan(Arc::clone(db), Arc::clone(sink));
    Ok(workspace)
}

/// The discovery list may be stale by the time the user clicks Add. Never
/// overwrite an existing workspace (including its aliases, PR or remote meta).
pub(crate) fn attach_worktree(
    db: &crate::db::Db,
    path: &str,
    meta: Option<serde_json::Value>,
    parent_id: String,
) -> Result<Workspace, String> {
    let (parent, parent_meta): (String, Option<String>) = db
        .read()
        .query_row(
            "SELECT path, meta FROM workspaces WHERE id=?1 AND parent_id IS NULL",
            [&parent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or("WORKTREE_CHANGED")?;
    if crate::db::remote_workspace_meta(parent_meta.as_deref()) || path.trim() != path {
        return Err("WORKTREE_CHANGED".into());
    }
    let branch = meta.as_ref().and_then(|m| m["worktree"]["branch"].as_str());
    crate::git_worktree::validate_linked_checkout(&parent, path, branch)?;
    crate::git_worktree::ensure_unregistered(db, path)?;
    write_workspace(
        db,
        path,
        meta,
        Some("worktree".into()),
        Some(parent_id),
        Some(&parent),
    )
}

/// Persist the row before notifying the sidebar. Callers schedule history
/// discovery separately so a worktree can be registered without a live UI.
pub(crate) fn upsert_workspace(
    db: &crate::db::Db,
    path: &str,
    meta: Option<serde_json::Value>,
    kind: Option<String>,
    parent_id: Option<String>,
) -> Result<Workspace, String> {
    write_workspace(db, path, meta, kind, parent_id, None)
}

fn write_workspace(
    db: &crate::db::Db,
    path: &str,
    meta: Option<serde_json::Value>,
    kind: Option<String>,
    parent_id: Option<String>,
    attach_parent: Option<&str>,
) -> Result<Workspace, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("empty path".to_string());
    }
    // Host-capability callers (plugin workspaces.add) may register paths that
    // do not exist on this machine (remote host / WSL distro) — meta presence
    // is the opt-in that skips the local is_dir check.
    if meta.is_none() {
        let dir = std::path::PathBuf::from(trimmed);
        if !dir.is_dir() {
            return Err(format!("not a directory: {trimmed}"));
        }
    }
    if let Some(m) = &meta {
        if m.as_object().is_none_or(|o| o.is_empty()) {
            return Err("meta must be a non-empty object when provided".to_string());
        }
    }
    let name = std::path::Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        // "/" 这类纯分隔符路径:file_name 为 None 且 trim 后为空 → 原串兜底,
        // 空名字进 db 只会换来一个无法辨认的侧栏条目。
        .unwrap_or_else(|| match trimmed.trim_end_matches(['/', '\\']) {
            "" => trimmed.to_string(),
            rest => rest.to_string(),
        });
    let id = uuid::Uuid::new_v4().to_string();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let meta_json = meta.as_ref().map(|m| m.to_string());
    {
        let conn = db.0.lock();
        if let Some(parent_path) = attach_parent {
            // Check the parent again in the same statement as the insert.
            // A concurrent registration must never turn into a metadata update.
            let changed = conn
                .execute(
                    "INSERT INTO workspaces(id, path, name, last_opened_at, kind, parent_id, meta)
                 SELECT ?1,?2,?3,?4,?5,?6,?7 FROM workspaces
                 WHERE id=?6 AND path=?8 AND parent_id IS NULL
                 ON CONFLICT(path) DO NOTHING",
                    rusqlite::params![
                        id,
                        trimmed,
                        name,
                        now,
                        kind,
                        parent_id,
                        meta_json,
                        parent_path
                    ],
                )
                .map_err(|e| e.to_string())?;
            if changed == 0 {
                return Err("WORKTREE_CHANGED".into());
            }
        } else {
            conn.execute(
                "INSERT INTO workspaces(id, path, name, last_opened_at, kind, parent_id, meta)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(path) DO UPDATE SET last_opened_at=excluded.last_opened_at,
                    kind=COALESCE(excluded.kind, workspaces.kind),
                    parent_id=COALESCE(excluded.parent_id, workspaces.parent_id),
                    meta=COALESCE(excluded.meta, workspaces.meta)",
                rusqlite::params![id, trimmed, name, now, kind, parent_id, meta_json],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    Ok(Workspace {
        id,
        path: trimmed.to_string(),
        name,
        last_opened_at: Some(now),
        sort_order: None,
        pinned: false,
        group_id: None,
        kind,
        parent_id,
        remote: meta
            .as_ref()
            .and_then(crate::engine::wsl_transport::from_workspace_meta)
            .is_some(),
        meta,
    })
}
/// Assign a workspace to a sidebar group (None = ungrouped). The group must
/// exist in app settings so a deleted group never lingers on a row.
#[tauri::command]
pub async fn set_workspace_group(
    state: tauri::State<'_, crate::AppState>,
    id: String,
    group_id: Option<String>,
) -> Result<(), String> {
    if let Some(gid) = group_id.as_deref() {
        let exists = crate::settings::read_settings()?
            .workspace_groups
            .iter()
            .any(|g| g.id == gid);
        if !exists {
            return Err(format!("unknown group: {gid}"));
        }
    }
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.0.lock();
        conn.execute(
            "UPDATE workspaces SET group_id=?2 WHERE id=?1",
            rusqlite::params![id, group_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(super) fn reorder_workspaces_blocking(
    db: &crate::db::Db,
    ids: &[String],
) -> Result<(), String> {
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    for (index, id) in ids.iter().enumerate() {
        tx.execute(
            "UPDATE workspaces SET sort_order=?2 WHERE id=?1",
            rusqlite::params![id, index as i64],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn reorder_workspaces(
    state: tauri::State<'_, crate::AppState>,
    ids: Vec<String>,
) -> Result<(), String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || reorder_workspaces_blocking(&db, &ids))
        .await
        .map_err(|e| e.to_string())?
}

/// Worktree children follow their parent row, so only top-level workspaces
/// (parent_id IS NULL) can be pinned.
pub(super) fn set_workspace_pinned_blocking(
    db: &crate::db::Db,
    id: &str,
    pinned: bool,
) -> Result<(), String> {
    let conn = db.0.lock();
    let changed = conn
        .execute(
            "UPDATE workspaces SET pinned=?2 WHERE id=?1 AND parent_id IS NULL",
            rusqlite::params![id, pinned],
        )
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err("workspace not found or is a worktree child".into());
    }
    Ok(())
}

/// Async + spawn_blocking like the other workspace writes: a sync command
/// runs on the main thread and would freeze the window while a background
/// index pass holds the writer lock.
#[tauri::command]
pub async fn set_workspace_pinned(
    state: tauri::State<'_, crate::AppState>,
    id: String,
    pinned: bool,
) -> Result<(), String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || set_workspace_pinned_blocking(&db, &id, pinned))
        .await
        .map_err(|e| e.to_string())?
}

/// Sync body of `remove_workspace`. Split out so the identity reclamation
/// below is reachable from a test without a Tauri `State`.
pub(super) fn remove_workspace_blocking(db: &crate::db::Db, id: &str) -> Result<(), String> {
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let path: Option<String> = tx
        .query_row(
            "SELECT path FROM workspaces WHERE id=?1",
            rusqlite::params![id],
            |r| r.get(0),
        )
        .ok();
    let deleted = tx
        .execute("DELETE FROM workspaces WHERE id=?1", rusqlite::params![id])
        .map_err(|e| e.to_string())?;
    if let Some(path) = path {
        // Same cleanup as delete_session: these identities are scoped to
        // sessions that no longer exist. Remote sessions have no `sessions`
        // row, so the workspace the frame was accepted in is matched directly
        // — without it their identities would never be reclaimed.
        // On Windows, AGY discovery can reassign a native session while its
        // accepted frames still carry the workspace used when recording them.
        tx.execute(
            "DELETE FROM accepted_internal_frames
              WHERE (workspace_path=?1 AND NOT (
                        ?2 AND engine='agy' AND EXISTS (
                            SELECT 1 FROM sessions AS s JOIN workspaces AS w ON w.path=s.workspace_path
                            WHERE s.engine=accepted_internal_frames.engine
                              AND s.session_id=accepted_internal_frames.session_id
                              AND s.workspace_path<>?1
                        )
                    ))
                 OR (engine, session_id) IN
                    (SELECT engine, session_id FROM sessions WHERE workspace_path=?1)",
            rusqlite::params![path, cfg!(windows)],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM sessions WHERE workspace_path=?1",
            rusqlite::params![path],
        )
        .map_err(|e| e.to_string())?;
        // 审批记录不声明 FK(sessions 行可能晚于计划到达),由清理路径级联。
        crate::engine::plan_review::delete_reviews_for_workspace(&tx, &path)?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    drop(conn);
    // A rolled-back removal must leave both memory and disk intact.
    if deleted > 0 {
        crate::slash_commands::snapshot::forget(db, id);
    }
    Ok(())
}

#[tauri::command]
pub async fn remove_workspace(
    state: tauri::State<'_, crate::AppState>,
    id: String,
) -> Result<(), String> {
    let db = Arc::clone(&state.db);
    let sink = Arc::clone(&state.sink);
    tauri::async_runtime::spawn_blocking(move || remove_workspace_blocking(&db, &id))
        .await
        .map_err(|e| e.to_string())??;
    sink.emit_sessions_changed();
    Ok(())
}
