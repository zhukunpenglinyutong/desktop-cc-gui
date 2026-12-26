use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};

static WRITE_STAMP: AtomicI64 = AtomicI64::new(0);

/// Monotonic write stamp sampled synchronously at the command entry point
/// before `spawn_blocking`. Even when two calls land in the same millisecond
/// or their blocking tasks acquire the writer mutex out of call order,
/// `next_write_stamp()` strictly increases with call order.
pub fn next_write_stamp() -> i64 {
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
        .saturating_mul(1_000);
    let mut prev = WRITE_STAMP.load(Ordering::Relaxed);
    loop {
        let next = wall.max(prev + 1);
        match WRITE_STAMP.compare_exchange_weak(prev, next, Ordering::SeqCst, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(actual) => prev = actual,
        }
    }
}

/// Raise the stamp counter past every stamp already on disk. The counter
/// restarts with the process, so a row stamped while the wall clock ran ahead
/// would otherwise make every later choice look stale (and be dropped by the
/// `updated_at` guard) until real time caught up.
fn seed_write_stamp(conn: &Connection) -> rusqlite::Result<()> {
    let stored: Option<i64> = conn.query_row(
        "SELECT MAX(updated_at) FROM (
             SELECT MAX(updated_at) AS updated_at FROM session_models
             UNION ALL SELECT MAX(updated_at) FROM session_efforts
             UNION ALL SELECT MAX(updated_at) FROM session_providers
         )",
        [],
        |r| r.get(0),
    )?;
    if let Some(stored) = stored {
        WRITE_STAMP.fetch_max(stored, Ordering::SeqCst);
    }
    Ok(())
}

/// Folded into the scanner's stat signature so a schema/derivation change
/// still invalidates cached parse results. Version 3 also revalidates the
/// workspace attribution of unchanged Qoder transcripts.
pub const CACHE_VERSION: &str = "3";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMetadata {
    pub id: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
}
/// Writer plus a dedicated read-only connection. WAL lets the reader run on
/// its own snapshot while the writer holds an index transaction; sharing one
/// connection made every `list_sessions`/`search` wait for a full FTS rebuild.
pub struct Db(pub Mutex<Connection>, Mutex<Connection>);

/// True when a workspace row's opaque meta says the tree lives on another host.
///
/// Today the only such marker is `wsl` (written by `plugin_add_workspace` for
/// distro paths that do not exist here). Local worktrees carry
/// `{ worktree: … }` and stay authoritative.
pub(crate) fn remote_workspace_meta(meta: Option<&str>) -> bool {
    meta.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .is_some_and(|value| {
            value
                .as_object()
                .is_some_and(|object| object.contains_key("wsl"))
        })
}

impl Db {
    /// Reader for hot query paths. Never use it for INSERT/UPDATE/DELETE:
    /// the connection runs with `query_only`, which rejects writes.
    pub fn read(&self) -> parking_lot::MutexGuard<'_, Connection> {
        self.1.lock()
    }

    /// Non-blocking passive WAL checkpoint so long-lived reader/writer
    /// connections do not let `app.db-wal` grow without bound after background
    /// index passes settle.
    pub fn wal_checkpoint_passive(&self) -> Result<(i64, i64), String> {
        let conn = self.0.lock();
        conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
            Ok((r.get(1)?, r.get(2)?))
        })
        .map_err(|e| e.to_string())
    }

    pub fn open() -> rusqlite::Result<Self> {
        Self::open_at(&crate::paths::db_path())
    }
    pub fn open_at(path: &std::path::Path) -> rusqlite::Result<Self> {
        // The db sits next to config.json (provider API keys): owner-only.
        // Touch the file first so the permission lands before sqlite's own
        // lazy creation can pick a looser umask default.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .open(path);
            if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
                eprintln!("[db] chmod 0600 {}: {e}", path.display());
            }
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // Cap retained WAL size after checkpoints so a multi-hundred-MB
        // first-time FTS index does not keep `app.db-wal` bloated forever.
        conn.pragma_update(None, "journal_size_limit", 16_i64 * 1024 * 1024)?;
        // The memory MCP child (a separate process the CLI spawns) writes
        // through its own connection while the app holds one: a busy writer
        // must wait for the short write lock, not fail the tool call.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // ON DELETE CASCADE keeps session_messages/messages_fts and
        // fts_state in step with every sessions-row delete path (session
        // delete, stale pruning, workspace removal) without each site
        // remembering the index tables. No pre-existing table declares an
        // FK, so enabling enforcement changes nothing else.
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&conn)?;
        seed_write_stamp(&conn)?;
        // A separate connection takes its own WAL snapshot. `query_only`
        // turns an accidental write here into an immediate SQLITE_READONLY
        // instead of a second writer racing the indexer.
        let reader = Connection::open(path)?;
        reader.busy_timeout(std::time::Duration::from_secs(5))?;
        reader.pragma_update(None, "query_only", true)?;
        // Fold any WAL left by a previous unclean exit into the main file so
        // the next write restarts the log and trims it to `journal_size_limit`.
        // PASSIVE never waits on other connections; failure only skips it.
        let _ = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
        Ok(Self(Mutex::new(conn), Mutex::new(reader)))
    }

    /// All registered workspace roots (session attribution + path confinement).
    pub fn workspace_paths(&self) -> Result<Vec<String>, String> {
        let conn = self.read();
        let mut stmt = conn
            .prepare("SELECT path FROM workspaces")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            match row {
                Ok(path) => out.push(path),
                Err(e) => eprintln!("[db] skipping undecodable workspace row: {e}"),
            }
        }
        Ok(out)
    }

    /// Workspace roots that live on *this* machine: [`workspace_paths`] minus the
    /// rows registered from another host. A plugin registers a remote tree with
    /// `meta = { wsl: { hostId, distro } }` precisely because the path exists
    /// only there; the same spelling here names a different directory, so a
    /// remote record must never widen a local read scope.
    pub fn local_workspace_paths(&self) -> Result<Vec<String>, String> {
        let conn = self.read();
        let mut stmt = conn
            .prepare("SELECT path, meta FROM workspaces")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            match row {
                Ok((path, meta)) => {
                    if !remote_workspace_meta(meta.as_deref()) {
                        out.push(path);
                    }
                }
                Err(e) => eprintln!("[db] skipping undecodable workspace row: {e}"),
            }
        }
        Ok(out)
    }

    /// Return the persistent registration identity for an exact workspace path.
    pub fn workspace_metadata(&self, path: &str) -> Result<Option<WorkspaceMetadata>, String> {
        let conn = self.read();
        let mut metadata = conn
            .query_row(
                "SELECT id, path, name FROM workspaces WHERE path=?1",
                [path],
                |row| {
                    Ok(WorkspaceMetadata {
                        id: row.get(0)?,
                        path: row.get(1)?,
                        name: row.get(2)?,
                        git_branch: None,
                        git_head: None,
                        dirty: None,
                    })
                },
            )
            .optional()
            .map_err(|error| error.to_string())?;
        drop(conn);

        if let Some(metadata) = metadata.as_mut() {
            if let Some(vcs) = crate::git::workspace_vcs_metadata(std::path::Path::new(&metadata.path)) {
                metadata.git_branch = vcs.git_branch;
                metadata.git_head = vcs.git_head;
                metadata.dirty = Some(vcs.dirty);
            }
        }
        Ok(metadata)
    }
    /// Directories the user explicitly granted file access to on top of the
    /// registered workspaces (the on-demand grant flow, files::grant_root).
    pub fn granted_roots(&self) -> Result<Vec<String>, String> {
        let conn = self.read();
        let mut stmt = conn
            .prepare("SELECT path FROM granted_roots ORDER BY granted_at")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            match row {
                Ok(path) => out.push(path),
                Err(e) => eprintln!("[db] skipping undecodable granted_roots row: {e}"),
            }
        }
        Ok(out)
    }

    pub fn add_granted_root(&self, path: &str) -> Result<(), String> {
        let conn = self.0.lock();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        conn.execute(
            "INSERT OR IGNORE INTO granted_roots(path, granted_at) VALUES(?1, ?2)",
            rusqlite::params![path, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn remove_granted_root(&self, path: &str) -> Result<(), String> {
        let conn = self.0.lock();
        // Keep a concurrent scan from seeing the grant disappear before the
        // corresponding revocation time is visible on the WAL reader.
        #[cfg(any(windows, test))]
        let conn = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let _removed = conn
            .execute("DELETE FROM granted_roots WHERE path=?1", [path])
            .map_err(|e| e.to_string())?;
        // An old AGY summary can name an extra directory that is itself a
        // registered project. Do not promote it to the owner on revocation.
        // Only a timestamp on an existing workspace survives, never a grant.
        #[cfg(any(windows, test))]
        if _removed > 0 {
            if let Err(error) = remember_agy_revocation(&conn, path) {
                // A history hint must never prevent revoking file access.
                eprintln!("[agy] failed to record workspace grant revocation: {error}");
            }
        }
        #[cfg(any(windows, test))]
        conn.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// The native id can arrive before the first history scan. Only a real
    /// creation can establish this binding, never a resume or inferred owner.
    #[cfg(any(windows, test))]
    pub(crate) fn remember_agy_workspace(
        &self,
        session_id: &str,
        workspace_path: &str,
    ) -> rusqlite::Result<()> {
        let conn = self.0.lock();
        // Keep the registered spelling for the foreign key. If two distinct
        // registrations fold to one key, accept only an exact match.
        let matches = matching_agy_workspaces(&conn, workspace_path)?;
        let registered = match matches.as_slice() {
            [only] => only,
            many => {
                let Some(exact) = many.iter().find(|path| *path == workspace_path) else {
                    return Ok(());
                };
                exact
            }
        };
        conn.execute(
            "INSERT OR IGNORE INTO session_workspaces(engine, session_id, workspace_path)
             SELECT 'agy', ?1, ?2 WHERE trim(?1)<>''",
            [session_id, registered],
        )?;
        Ok(())
    }

    /// Per-plugin KV value (plugins::plugin_storage_get). Stored as JSON text;
    /// a corrupt row surfaces as an error instead of a silent `None` so the
    /// plugin host notices instead of losing state quietly.
    /// Devices that have reached the LAN bridge, newest first. `approved_at`
    /// being set is what lets a device through: the user approves each new
    /// device in the app before it can see or drive anything.
    pub fn web_devices(&self) -> Result<Vec<crate::web::WebDevice>, String> {
        let conn = self.read();
        let mut stmt = conn
            .prepare(
                "SELECT id, user_agent, created_at, last_seen_at, approved_at, name
                 FROM web_devices ORDER BY COALESCE(approved_at, 0) DESC, last_seen_at DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(crate::web::WebDevice {
                    id: r.get(0)?,
                    user_agent: r.get(1)?,
                    created_at: r.get(2)?,
                    last_seen_at: r.get(3)?,
                    approved_at: r.get(4)?,
                    name: r.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    pub fn web_device_get(&self, id: &str) -> Result<Option<crate::web::WebDevice>, String> {
        let conn = self.read();
        conn.query_row(
            "SELECT id, user_agent, created_at, last_seen_at, approved_at, name
             FROM web_devices WHERE id=?1",
            rusqlite::params![id],
            |r| {
                Ok(crate::web::WebDevice {
                    id: r.get(0)?,
                    user_agent: r.get(1)?,
                    created_at: r.get(2)?,
                    last_seen_at: r.get(3)?,
                    approved_at: r.get(4)?,
                    name: r.get(5)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// Remember a device that is asking for access (idempotent: a device that
    /// keeps polling just refreshes `last_seen_at`, and an approval survives).
    pub fn web_device_touch(&self, id: &str, user_agent: &str, now: i64) -> Result<(), String> {
        let conn = self.0.lock();
        conn.execute(
            "INSERT INTO web_devices (id, user_agent, created_at, last_seen_at)
             VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(id) DO UPDATE SET last_seen_at=?3,
               user_agent=CASE WHEN excluded.user_agent != '' THEN excluded.user_agent ELSE user_agent END",
            rusqlite::params![id, user_agent, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Remember the model id a session ran, spelled as the picker spells it
    /// ("provider/model"). The engine's own transcript keeps only the bare
    /// model name, so this row is the session's provider + model memory for
    /// every other client and for the next app start.
    pub fn remember_session_model(
        &self,
        engine: &str,
        session_id: &str,
        model: &str,
        now: i64,
    ) -> Result<(), String> {
        Self::write_session_model(&self.0.lock(), engine, session_id, model, now, false)?;
        Ok(())
    }

    /// A client may still see the previous channel while its session list is
    /// refreshing. Check ownership under the same write lock as the upsert.
    pub fn remember_model_for_provider(
        &self,
        engine: &str,
        session_id: &str,
        provider: Option<&str>,
        model: &str,
        now: i64,
    ) -> Result<bool, String> {
        let mut conn = self.0.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let matches: bool = tx
            .query_row(
                "SELECT ?3 IS (SELECT provider_id FROM session_providers
                                WHERE engine=?1 AND session_id=?2)",
                rusqlite::params![engine, session_id, provider],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        let written =
            matches && Self::write_session_model(&tx, engine, session_id, model, now, false)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(written)
    }

    // Compare timestamps only within one channel. A delayed switch must
    // replace both the old selector and its stamp, or a newer write by the
    // previous owner could block the first valid pick on the new channel.
    fn write_session_model(
        conn: &Connection,
        engine: &str,
        session_id: &str,
        model: &str,
        now: i64,
        replace_owner: bool,
    ) -> Result<bool, String> {
        let written = conn.execute(
            "INSERT INTO session_models(engine, session_id, model, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(engine, session_id) DO UPDATE
                SET model=excluded.model, updated_at=excluded.updated_at
              WHERE ?5 OR excluded.updated_at >= session_models.updated_at",
            rusqlite::params![engine, session_id, model, now, replace_owner],
        )
        .map_err(|e| e.to_string())?;
        Ok(written != 0)
    }

    /// Remember the reasoning effort a session ran, beside its model. The
    /// picker follows the session, so a session reopened after a restart — or
    /// on the phone — keeps running the level it used instead of the engine
    /// default.
    pub fn remember_session_effort(
        &self,
        engine: &str,
        session_id: &str,
        effort: &str,
        now: i64,
    ) -> Result<(), String> {
        let conn = self.0.lock();
        conn.execute(
            "INSERT INTO session_efforts(engine, session_id, effort, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(engine, session_id) DO UPDATE
                SET effort=excluded.effort, updated_at=excluded.updated_at
              WHERE excluded.updated_at >= session_efforts.updated_at",
            rusqlite::params![engine, session_id, effort, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Remember the in-app channel a session ran. Spawn injects that channel's
    /// env onto the child and never rewrites the CLI's own files, so this row
    /// is what keeps two concurrent sessions of the same engine on different
    /// channels across restarts and other clients.
    pub fn remember_session_provider(
        &self,
        engine: &str,
        session_id: &str,
        provider_id: &str,
        now: i64,
        reset_model: bool,
    ) -> Result<(), String> {
        let mut conn = self.0.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let written = tx.execute(
            "INSERT INTO session_providers(engine, session_id, provider_id, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(engine, session_id) DO UPDATE
                SET provider_id=excluded.provider_id, updated_at=excluded.updated_at
              WHERE excluded.updated_at >= session_providers.updated_at",
            rusqlite::params![engine, session_id, provider_id, now],
        )
        .map_err(|e| e.to_string())?;
        if reset_model && written != 0 {
            Self::write_session_model(&tx, engine, session_id, "", now, true)?;
        }
        tx.commit().map_err(|e| e.to_string())
    }

    /// Bind the first provider observed for a session without allowing a
    /// delayed launch acknowledgement to replace an established binding.
    /// The initial model belongs to the same insert-only transaction, so a
    /// losing first bind cannot overwrite the winner's model record either.
    pub fn bind_session_provider_if_absent(
        &self,
        engine: &str,
        session_id: &str,
        provider_id: &str,
        model: Option<&str>,
        now: i64,
    ) -> Result<bool, String> {
        let mut conn = self.0.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let inserted = tx
            .execute(
                "INSERT INTO session_providers(engine, session_id, provider_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(engine, session_id) DO NOTHING",
                rusqlite::params![engine, session_id, provider_id, now],
            )
            .map_err(|e| e.to_string())?
            != 0;
        if inserted {
            if let Some(model) = model {
                Self::write_session_model(&tx, engine, session_id, model, now, true)?;
            } else {
                // An unbound legacy session may have a model from an old default.
                tx.execute(
                    "DELETE FROM session_models WHERE engine=?1 AND session_id=?2",
                    rusqlite::params![engine, session_id],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(inserted)
    }

    /// Approve (or re-approve) a device. Unknown ids are ignored: the row is
    /// created by the device's own request, never by the UI.
    pub fn web_device_approve(&self, id: &str, now: i64) -> Result<bool, String> {
        let conn = self.0.lock();
        let changed = conn
            .execute(
                "UPDATE web_devices SET approved_at=?2 WHERE id=?1",
                rusqlite::params![id, now],
            )
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    /// Remember a name for a paired device. An empty name clears it, so the row
    /// falls back to the user-agent summary on its own.
    pub fn web_device_set_name(&self, id: &str, name: &str) -> Result<bool, String> {
        let conn = self.0.lock();
        let trimmed = name.trim();
        let changed = conn
            .execute(
                "UPDATE web_devices SET name=?2 WHERE id=?1",
                rusqlite::params![id, (!trimmed.is_empty()).then_some(trimmed)],
            )
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    /// Revoke a device; its cookie stops matching on the next request.
    pub fn web_device_revoke(&self, id: &str) -> Result<bool, String> {
        let conn = self.0.lock();
        let changed = conn
            .execute("DELETE FROM web_devices WHERE id=?1", rusqlite::params![id])
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    pub fn plugin_kv_get(
        &self,
        plugin_id: &str,
        key: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let conn = self.read();
        let raw: Option<String> = conn
            .query_row(
                "SELECT value FROM plugin_kv WHERE plugin_id=?1 AND key=?2",
                rusqlite::params![plugin_id, key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        match raw {
            None => Ok(None),
            Some(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|e| format!("decode plugin_kv[{plugin_id}/{key}]: {e}")),
        }
    }

    pub fn plugin_kv_set(
        &self,
        plugin_id: &str,
        key: &str,
        value: &serde_json::Value,
    ) -> Result<(), String> {
        let text = serde_json::to_string(value).map_err(|e| e.to_string())?;
        let conn = self.0.lock();
        conn.execute(
            "INSERT INTO plugin_kv(plugin_id, key, value) VALUES(?1, ?2, ?3)
             ON CONFLICT(plugin_id, key) DO UPDATE SET value=excluded.value",
            rusqlite::params![plugin_id, key, text],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn plugin_kv_delete(&self, plugin_id: &str, key: &str) -> Result<(), String> {
        let conn = self.0.lock();
        conn.execute(
            "DELETE FROM plugin_kv WHERE plugin_id=?1 AND key=?2",
            rusqlite::params![plugin_id, key],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Whole-plugin wipe: uninstall with delete_data, and the tombstone purge
    /// after the 30-day retention window (plugins::KV_TOMBSTONE_TTL_SECS).
    pub fn plugin_kv_delete_all(&self, plugin_id: &str) -> Result<(), String> {
        let conn = self.0.lock();
        conn.execute(
            "DELETE FROM plugin_kv WHERE plugin_id=?1",
            rusqlite::params![plugin_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn record_accepted_internal_frame_hash(
        &self,
        engine: &str,
        session_id: &str,
        frame_hash: &str,
        workspace_path: &str,
    ) -> Result<bool, String> {
        // Search uses a separate WAL reader. It must see the new identity
        // and the invalidated index stamp in the same snapshot.
        let mut writer = self.0.lock();
        let conn = writer.transaction().map_err(|error| error.to_string())?;
        let changed = conn
            .execute(
                "INSERT OR IGNORE INTO accepted_internal_frames(engine, session_id, frame_hash, workspace_path)
                 VALUES(?1, ?2, ?3, ?4)",
                rusqlite::params![engine, session_id, frame_hash, workspace_path],
            )
            .map_err(|error| error.to_string())?;
        if changed == 0 {
            return Ok(false);
        }
        // The FTS stamp only tracks file stat + INDEX_VERSION, so a frame the
        // engine already wrote (and the indexer may already have ingested)
        // would stay searchable forever. Drop the stamp in this transaction:
        // PENDING_FROM treats a missing row as pending and the next pass
        // re-indexes with this identity hidden. Stale session_messages rows
        // are replaced by that re-index.
        conn.execute(
            "DELETE FROM fts_state WHERE engine=?1 AND session_id=?2",
            rusqlite::params![engine, session_id],
        )
        .map_err(|error| error.to_string())?;
        conn.commit().map_err(|error| error.to_string())?;
        Ok(true)
    }

    pub fn accepted_internal_frames(
        &self,
        engine: &str,
        session_id: &str,
    ) -> Result<(HashSet<String>, String), String> {
        let conn = self.read();
        accepted_internal_frames_from(&conn, engine, session_id)
    }

    /// Every recorded identity, grouped `engine -> session -> set`, plus a
    /// signature over the whole table. The scanner folds the table signature
    /// into its global stat signature so newly recorded identities re-open a
    /// scan that no file change would otherwise justify, and compares each
    /// row's stored per-session signature to decide which files to re-derive.
    pub fn accepted_internal_frame_index(&self) -> Result<(AcceptedFrameIndex, String), String> {
        let conn = self.read();
        let mut stmt = conn
            .prepare(
                "SELECT engine, session_id, frame_hash FROM accepted_internal_frames
                 ORDER BY engine, session_id, frame_hash",
            )
            .map_err(|error| error.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| error.to_string())?;
        let mut index: HashMap<String, HashMap<String, HashSet<String>>> = HashMap::new();
        let mut hasher = Sha256::new();
        let mut any = false;
        for row in rows {
            let (engine, session_id, frame_hash) = row.map_err(|error| error.to_string())?;
            hasher.update(engine.as_bytes());
            hasher.update(b"/");
            hasher.update(session_id.as_bytes());
            hasher.update(b"/");
            hasher.update(frame_hash.as_bytes());
            any = true;
            index
                .entry(engine)
                .or_default()
                .entry(session_id)
                .or_default()
                .insert(frame_hash);
        }
        // Per-session signatures are derived once here: the scanner asks for
        // them per candidate file, and re-hashing a set per candidate would
        // make a cold scan quadratic in recorded frames.
        let index = index
            .into_iter()
            .map(|(engine, sessions)| {
                let sessions = sessions
                    .into_iter()
                    .map(|(session_id, hashes)| {
                        let signature = accepted_frame_set_signature(&hashes);
                        (session_id, AcceptedFrameSet { hashes, signature })
                    })
                    .collect();
                (engine, sessions)
            })
            .collect();
        let signature = if any {
            format!("{:x}", hasher.finalize())
        } else {
            String::new()
        };
        Ok((index, signature))
    }
}

/// One session's recorded frame identities plus the signature that identifies
/// the set. An empty set signs as `""`, matching the stored column default so
/// sessions that never carried an internal frame are never re-derived.
#[derive(Debug, Default)]
pub struct AcceptedFrameSet {
    pub hashes: HashSet<String>,
    pub signature: String,
}

/// Recorded frame identities grouped by engine, then native session id.
pub type AcceptedFrameIndex = HashMap<String, HashMap<String, AcceptedFrameSet>>;

/// Identity set plus its signature, readable through a caller-owned connection.
/// The indexer re-checks the signature under its write lock (same connection),
/// so a frame recorded while a file was being parsed cannot be published.
pub(crate) fn accepted_internal_frames_from(
    conn: &rusqlite::Connection,
    engine: &str,
    session_id: &str,
) -> Result<(HashSet<String>, String), String> {
    let mut stmt = conn
        .prepare(
            "SELECT frame_hash FROM accepted_internal_frames WHERE engine=?1 AND session_id=?2 ORDER BY frame_hash",
        )
        .map_err(|error| error.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![engine, session_id], |row| {
            row.get::<_, String>(0)
        })
        .map_err(|error| error.to_string())?;
    let mut hashes = HashSet::new();
    for row in rows {
        hashes.insert(row.map_err(|error| error.to_string())?);
    }
    let signature = accepted_frame_set_signature(&hashes);
    Ok((hashes, signature))
}

/// Identity of one session's accepted-frame set: two sets with the same
/// members produce the same signature regardless of insertion order.
pub fn accepted_frame_set_signature(hashes: &HashSet<String>) -> String {
    if hashes.is_empty() {
        return String::new();
    }
    let mut ordered: Vec<&str> = hashes.iter().map(String::as_str).collect();
    ordered.sort_unstable();
    let mut hasher = Sha256::new();
    for hash in ordered {
        hasher.update(hash.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}
#[tauri::command]
pub fn workspace_metadata(
    db: tauri::State<'_, std::sync::Arc<Db>>,
    plugin_id: String,
    workspace_path: String,
) -> Result<WorkspaceMetadata, String> {
    let (enabled, quarantined, permissions) = crate::plugins::plugin_access(&plugin_id)?;
    if !enabled {
        return Err(format!("{plugin_id}: plugin is disabled"));
    }
    if quarantined {
        return Err(format!("{plugin_id}: plugin is quarantined"));
    }
    if !permissions.iter().any(|permission| permission == "workspace.metadata.read") {
        return Err(format!("{plugin_id}: missing workspace.metadata.read permission"));
    }
    db.workspace_metadata(workspace_path.trim())?
        .ok_or_else(|| format!("workspace is not registered: {}", workspace_path.trim()))
}
/// One-time import of the legacy desktop-cc-gui workspace list
/// (`paths::legacy_workspaces_path`): old users open the upgrade and find
/// their sidebar intact. Rows already registered (same path) only adopt the
/// legacy order; new paths are inserted with their legacy id/name. Guarded
/// by a meta flag so a workspace removed in the new app is never
/// resurrected on the next launch.
pub fn import_legacy_workspaces_once(db: &Db) -> Result<(), String> {
    import_legacy_workspaces_from(db, &crate::paths::legacy_workspaces_path())
}

fn import_legacy_workspaces_from(db: &Db, path: &std::path::Path) -> Result<(), String> {
    let conn = db.0.lock();
    let done = conn
        .query_row(
            "SELECT value FROM meta WHERE key='legacy_workspaces_import_v1'",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok();
    if done.is_some() {
        return Ok(());
    }

    if path.is_file() {
        let content =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let legacy: Vec<serde_json::Value> =
            serde_json::from_str(&content).map_err(|e| format!("parse {}: {e}", path.display()))?;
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

        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let mut index = 0i64;
        let mut imported_paths = std::collections::HashSet::new();
        for (_, w) in &entries {
            let path = w.get("path").and_then(|v| v.as_str()).unwrap_or("").trim();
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
                rusqlite::params![id, path, name, index, group_id],
            )
            .map_err(|e| e.to_string())?;
            imported_paths.insert(path.to_string());
            index += 1;
        }

        // Worktree children (legacy kind:"worktree" + parentId). A child is
        // imported only when its parent made it into the db — resolved
        // parentId → parent's legacy row → path → db row (which may carry a
        // pre-existing new-app id after an ON CONFLICT keep) — and the
        // directory still exists on disk (stale worktree checkouts are
        // common; the parent rows above import unconditionally by design).
        {
            let mut id_stmt = tx
                .prepare("SELECT id, path FROM workspaces")
                .map_err(|e| e.to_string())?;
            let path_to_id: std::collections::HashMap<String, String> = id_stmt
                .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(0)?)))
                .map_err(|e| e.to_string())?
                .flatten()
                .collect();
            drop(id_stmt);
            for w in &legacy {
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
                    eprintln!(
                        "[db] legacy import: worktree child {path} skipped (directory gone)"
                    );
                    continue;
                }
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
                tx.execute(
                    "INSERT INTO workspaces(id, path, name, sort_order, kind, parent_id)
                     VALUES(?1,?2,?3,?4,'worktree',?5)
                     ON CONFLICT(path) DO UPDATE SET
                        kind=COALESCE(workspaces.kind, excluded.kind),
                        parent_id=COALESCE(workspaces.parent_id, excluded.parent_id)",
                    rusqlite::params![id, path, name, index, parent_db_id],
                )
                .map_err(|e| e.to_string())?;
                imported_paths.insert(path.to_string());
                index += 1;
            }
        }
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
            .flatten()
            .collect();
        drop(stmt);
        for (id, row_path) in remaining {
            if imported_paths.contains(&row_path) {
                continue;
            }
            tx.execute(
                "UPDATE workspaces SET sort_order=?2 WHERE id=?1",
                rusqlite::params![id, index],
            )
            .map_err(|e| e.to_string())?;
            index += 1;
        }
        tx.commit().map_err(|e| e.to_string())?;
    }

    // Flag set even without a legacy file (fresh machine): never re-probe.
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('legacy_workspaces_import_v1', '1')",
        [],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(any(windows, test))]
fn matching_agy_workspaces(conn: &Connection, path: &str) -> rusqlite::Result<Vec<String>> {
    use crate::history::discovery::agy_path_key;
    let key = agy_path_key(path.as_ref());
    let mut stmt = conn.prepare("SELECT path FROM workspaces")?;
    let mut rows = stmt.query([])?;
    let mut matches = Vec::new();
    while let Some(row) = rows.next()? {
        match row.get::<_, String>(0) {
            Ok(path) if agy_path_key(path.as_ref()) == key => matches.push(path),
            Ok(_) => {}
            Err(e) => eprintln!("[agy] skipping undecodable registered workspace: {e}"),
        }
    }
    Ok(matches)
}

#[cfg(any(windows, test))]
fn remember_agy_revocation(conn: &Connection, path: &str) -> rusqlite::Result<()> {
    for registered in matching_agy_workspaces(conn, path)? {
        conn.execute(
            "UPDATE workspaces SET agy_revoked_at=CAST(unixepoch('subsec') * 1000 AS INTEGER)
             WHERE path=?1",
            [registered],
        )?;
    }
    Ok(())
}

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS workspaces(
            id TEXT PRIMARY KEY,
            path TEXT UNIQUE NOT NULL,
            name TEXT NOT NULL,
            last_opened_at INTEGER
        );
        CREATE TABLE IF NOT EXISTS pi_workspace_trust(
            workspace_id TEXT PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
            path TEXT NOT NULL,
            root TEXT NOT NULL,
            directory_id TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS sessions(
            engine TEXT NOT NULL,
            session_id TEXT NOT NULL,
            workspace_path TEXT NOT NULL,
            file_path TEXT NOT NULL,
            file_size INTEGER NOT NULL,
            file_mtime_ms INTEGER NOT NULL,
            title TEXT NOT NULL DEFAULT '',
            preview TEXT NOT NULL DEFAULT '',
            created_at INTEGER,
            updated_at INTEGER,
            message_count INTEGER NOT NULL DEFAULT 0,
            pinned INTEGER NOT NULL DEFAULT 0,
            custom_title TEXT,
            PRIMARY KEY(engine, session_id)
        );
        CREATE INDEX IF NOT EXISTS idx_sessions_workspace ON sessions(workspace_path);
        -- App-owned archive markers. CLI transcripts remain untouched; the
        -- independent marker survives scanner upserts and workspace re-adds.
        -- The snapshot also covers plugin-fed remote sessions, which have no
        -- local row in `sessions`.
        CREATE TABLE IF NOT EXISTS session_archives(
            engine TEXT NOT NULL,
            session_id TEXT NOT NULL,
            workspace_path TEXT NOT NULL,
            snapshot_json TEXT NOT NULL,
            archived_at INTEGER NOT NULL,
            PRIMARY KEY(engine, session_id)
        );
        CREATE INDEX IF NOT EXISTS idx_session_archives_workspace
            ON session_archives(workspace_path);
        CREATE TABLE IF NOT EXISTS meta(
            key TEXT PRIMARY KEY,
            value TEXT
        );
        CREATE TABLE IF NOT EXISTS granted_roots(
            path TEXT PRIMARY KEY,
            granted_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS session_workspaces(
            engine TEXT NOT NULL,
            session_id TEXT NOT NULL,
            workspace_path TEXT NOT NULL REFERENCES workspaces(path) ON DELETE CASCADE,
            PRIMARY KEY(engine, session_id)
        );
        CREATE TABLE IF NOT EXISTS web_devices(
            id TEXT PRIMARY KEY,
            user_agent TEXT NOT NULL DEFAULT '',
            created_at INTEGER NOT NULL,
            last_seen_at INTEGER NOT NULL,
            approved_at INTEGER,
            name TEXT
        );
        CREATE TABLE IF NOT EXISTS plugin_kv(
            plugin_id TEXT NOT NULL,
            key TEXT NOT NULL,
            value TEXT NOT NULL,
            PRIMARY KEY(plugin_id, key)
        );
        -- `workspace_path` is the workspace the frame was accepted in. A
        -- remote session has no `sessions` row, so a purge that joins through
        -- it can never reach these identities; the column is what lets
        -- removing a workspace reclaim them.
        CREATE TABLE IF NOT EXISTS accepted_internal_frames(
            engine TEXT NOT NULL,
            session_id TEXT NOT NULL,
            frame_hash TEXT NOT NULL,
            workspace_path TEXT NOT NULL DEFAULT '',
            PRIMARY KEY(engine, session_id, frame_hash)
        );
        CREATE TABLE IF NOT EXISTS session_models(
            engine TEXT NOT NULL,
            session_id TEXT NOT NULL,
            model TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY(engine, session_id)
        );
        -- Reasoning effort the session last ran, same shape and same reason as
        -- the model row above: the transcript is not a reliable carrier, and a
        -- session reopened here must keep running the level it used.
        CREATE TABLE IF NOT EXISTS session_efforts(
            engine TEXT NOT NULL,
            session_id TEXT NOT NULL,
            effort TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY(engine, session_id)
        );
        -- Channel the session last ran. Spawn injects env from this id; the
        -- CLI's own files stay official so concurrent sessions can differ.
        CREATE TABLE IF NOT EXISTS session_providers(
            engine TEXT NOT NULL,
            session_id TEXT NOT NULL,
            provider_id TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY(engine, session_id)
        );
        -- Message bodies for full-text search. The transcript files stay
        -- the source of truth; this table is a derived index rebuilt by
        -- history::search::index_pending whenever a file's stat moves.
        CREATE TABLE IF NOT EXISTS session_messages(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            engine TEXT NOT NULL,
            session_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            role TEXT NOT NULL,
            text TEXT NOT NULL,
            ts_ms INTEGER,
            UNIQUE(engine, session_id, seq),
            FOREIGN KEY(engine, session_id)
                REFERENCES sessions(engine, session_id) ON DELETE CASCADE
        );
        -- External-content FTS5: text lives once in session_messages, the
        -- FTS table is index-only and the triggers sync both in the same
        -- transaction. trigram because unicode61 (agentsview's choice) has
        -- no CJK substring capability: a run of Chinese is one token there,
        -- while trigram gives substring match for Chinese and English alike.
        CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
            text,
            content='session_messages',
            content_rowid='id',
            tokenize='trigram'
        );
        CREATE TRIGGER IF NOT EXISTS session_messages_ai AFTER INSERT ON session_messages BEGIN
            INSERT INTO messages_fts(rowid, text) VALUES(new.id, new.text);
        END;
        CREATE TRIGGER IF NOT EXISTS session_messages_ad AFTER DELETE ON session_messages BEGIN
            INSERT INTO messages_fts(messages_fts, rowid, text) VALUES('delete', old.id, old.text);
        END;
        CREATE TRIGGER IF NOT EXISTS session_messages_au AFTER UPDATE ON session_messages BEGIN
            INSERT INTO messages_fts(messages_fts, rowid, text) VALUES('delete', old.id, old.text);
            INSERT INTO messages_fts(rowid, text) VALUES(new.id, new.text);
        END;
        -- Per-session index stamp: a session re-parses only when its file
        -- stat or the index derivation version moved. Cascade-kept with the
        -- sessions row like session_messages.
        CREATE TABLE IF NOT EXISTS fts_state(
            engine TEXT NOT NULL,
            session_id TEXT NOT NULL,
            file_size INTEGER NOT NULL,
            file_mtime_ms INTEGER NOT NULL,
            version TEXT NOT NULL,
            indexed_at INTEGER NOT NULL,
            PRIMARY KEY(engine, session_id),
            FOREIGN KEY(engine, session_id)
                REFERENCES sessions(engine, session_id) ON DELETE CASCADE
        );
        -- 计划预览与人工审批的审批事实源(engine/plan_review.rs)。独立于
        -- session_messages 搜索索引,不声明 FK:sessions 行由扫描器从
        -- transcript 建立,可能晚于计划记录到达,删除由 sessions 的清理
        -- 路径显式级联(delete_reviews_for_session/_workspace)。
        CREATE TABLE IF NOT EXISTS plan_reviews(
            plan_id TEXT NOT NULL,
            engine TEXT NOT NULL,
            session_id TEXT NOT NULL,
            workspace_path TEXT NOT NULL,
            run_id TEXT,
            revision INTEGER NOT NULL,
            title TEXT NOT NULL DEFAULT '',
            content TEXT NOT NULL,
            content_hash TEXT NOT NULL,
            complete INTEGER NOT NULL DEFAULT 0,
            review_kind TEXT NOT NULL,
            native_plan_id TEXT,
            exec_permission TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL,
            execution TEXT NOT NULL DEFAULT 'not_started',
            decision TEXT,
            decision_intent_at INTEGER,
            applied_at INTEGER,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            superseded_by INTEGER,
            PRIMARY KEY(plan_id, revision)
        );
        CREATE INDEX IF NOT EXISTS idx_plan_reviews_session
            ON plan_reviews(engine, session_id);
        -- 持久记忆条目(memory.rs):每个 Bot 一份 MEMORY(target='memory',
        -- bot_id=Bot id),全局共用一份 USER(target='user', bot_id='')。
        -- 上限是写入时的闸,不是存储的约束:超限的写入被拒绝而不是截断。
        CREATE TABLE IF NOT EXISTS memory_entries(
            id TEXT PRIMARY KEY,
            target TEXT NOT NULL,
            bot_id TEXT NOT NULL DEFAULT '',
            content TEXT NOT NULL,
            source TEXT NOT NULL DEFAULT 'user',
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_memory_scope
            ON memory_entries(target, bot_id);
        -- 待审批写入(memory/pending.rs):开启「写入需要审批」后,模型/复盘的
        -- 写入先落在这里,用户批准才执行。target_snapshot 是暂存时目标条目的
        -- 原文,审批时原文已变就拒绝执行(而不是覆盖用户的编辑)。
        CREATE TABLE IF NOT EXISTS pending_memory_writes(
            id TEXT PRIMARY KEY,
            target TEXT NOT NULL,
            bot_id TEXT NOT NULL DEFAULT '',
            op TEXT NOT NULL,
            content TEXT,
            old_text TEXT,
            target_entry_id TEXT,
            target_snapshot TEXT,
            origin TEXT NOT NULL DEFAULT 'agent',
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_pending_memory_scope
            ON pending_memory_writes(target, bot_id);
        ",
    )?;
    // NB: no `cache_version` meta row — it was written but never read; cache
    // freshness is carried by the scanner's stat signature (see CACHE_VERSION).
    retire_usage_ledger(conn)?;
    // Additive migration: a name the user gave a paired device, shown instead
    // of the user-agent summary.
    let has_device_name = conn
        .prepare("PRAGMA table_info(web_devices)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "name");
    if !has_device_name {
        conn.execute("ALTER TABLE web_devices ADD COLUMN name TEXT", [])?;
    }

    // Additive migration: user-defined workspace order (drag reorder).
    let has_sort_order = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "sort_order");
    if !has_sort_order {
        conn.execute("ALTER TABLE workspaces ADD COLUMN sort_order INTEGER", [])?;
    }
    #[cfg(any(windows, test))]
    if !conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('workspaces') WHERE name='agy_revoked_at')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        conn.execute("ALTER TABLE workspaces ADD COLUMN agy_revoked_at INTEGER", [])?;
    }
    let has_pinned = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "pinned");
    if !has_pinned {
        conn.execute("ALTER TABLE workspaces ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0", [])?;
    }

    // Additive migration: sidebar group assignment (工作区分组), matching the
    // legacy app's per-workspace `settings.groupId` in workspaces.json.
    let has_group_id = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "group_id");
    if !has_group_id {
        conn.execute("ALTER TABLE workspaces ADD COLUMN group_id TEXT", [])?;
    }
    // Additive migration: history hides only internal frames accepted by a
    // live validator. The signature participates in scanner reuse decisions.
    let has_accepted_frames_signature = conn
        .prepare("PRAGMA table_info(sessions)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "accepted_frames_signature");
    if !has_accepted_frames_signature {
        conn.execute(
            "ALTER TABLE sessions ADD COLUMN accepted_frames_signature TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }

    // 原生标题的上次观测值与 sidecar 签名单独保存，不混入消息帧身份。
    let mut added_native_title_columns = false;
    for (name, definition) in [
        ("native_title", "TEXT"),
        ("native_title_signature", "TEXT NOT NULL DEFAULT ''"),
    ] {
        let exists = conn.prepare("PRAGMA table_info(sessions)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .flatten().any(|column| column == name);
        if !exists {
            conn.execute(&format!("ALTER TABLE sessions ADD COLUMN {name} {definition}"), [])?;
            added_native_title_columns = true;
        }
    }
    if added_native_title_columns {
        // 新列尚无观测值，不能沿用此前的全局扫描缓存。
        conn.execute("DELETE FROM meta WHERE key='stat_signature'", [])?;
    }

    // Additive migration: opaque per-workspace metadata from host-capability
    // callers (plugin `workspaces.add`, e.g. { wsl: { hostId, distro } } for
    // remote distro paths that do not exist on this machine).
    let has_meta = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "meta");
    if !has_meta {
        conn.execute("ALTER TABLE workspaces ADD COLUMN meta TEXT", [])?;
    }

    // Additive migration: recorded frame identities carry the workspace they
    // were accepted in. Remote sessions never get a `sessions` row, so without
    // this the workspace purge cannot reach their rows and the table grows
    // until the global cap rejects every later recording.
    let has_frame_workspace = conn
        .prepare("PRAGMA table_info(accepted_internal_frames)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "workspace_path");
    if !has_frame_workspace {
        conn.execute(
            "ALTER TABLE accepted_internal_frames ADD COLUMN workspace_path TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }

    // Additive migration: git worktree children hang under their parent
    // workspace row in the sidebar (kind="worktree"). Matches the legacy
    // app's per-workspace `kind` in workspaces.json.
    let has_kind = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "kind");
    if !has_kind {
        conn.execute("ALTER TABLE workspaces ADD COLUMN kind TEXT", [])?;
    }

    // Additive migration: worktree child's parent workspace row
    // (parent_id → workspaces.id; only set when kind="worktree").
    let has_parent_id = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .any(|name| name == "parent_id");
    if !has_parent_id {
        conn.execute("ALTER TABLE workspaces ADD COLUMN parent_id TEXT", [])?;
    }
    // Codex tool rows now contribute to sidebar counts and full-text search.
    // Invalidate the two derived records together; the scanner reads the
    // native file again and retains user-managed session metadata.
    let tx = conn.unchecked_transaction()?;
    if tx.execute(
        "INSERT OR IGNORE INTO meta(key,value) VALUES('codex_history_tool_rows_v1','1')",
        [],
    )? != 0 {
        tx.execute("UPDATE sessions SET file_mtime_ms=-1 WHERE engine='codex'", [])?;
        tx.execute("DELETE FROM fts_state WHERE engine='codex'", [])?;
        tx.execute("DELETE FROM meta WHERE key='stat_signature'", [])?;
    }
    tx.commit()?;
    Ok(())
}

/// The old in-app usage ledger (settings 用量) is retired: usage statistics are
/// now computed read-only from each CLI's own session logs (`usage_stats`,
/// separate usage-stats.db). Nothing writes or reads the table any more, but
/// it is renamed rather than dropped: it holds turns of engines the new
/// scanner does not cover yet and history whose CLI logs were cleaned up, so
/// the data stays recoverable. A later release can drop the legacy table.
fn retire_usage_ledger(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let table_exists = |name: &str| -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
    };
    if table_exists("usage_ledger")? && !table_exists("usage_ledger_legacy")? {
        conn.execute_batch(
            "ALTER TABLE usage_ledger RENAME TO usage_ledger_legacy;
             DROP INDEX IF EXISTS idx_usage_ledger_ts;",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_pin_migration_defaults_to_unpinned() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE workspaces(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, name TEXT NOT NULL, last_opened_at INTEGER);
             INSERT INTO workspaces(id, path, name) VALUES('w1', '/ws', 'ws');",
        )
        .unwrap();
        migrate(&conn).unwrap();
        let pinned: i64 = conn
            .query_row("SELECT pinned FROM workspaces WHERE id='w1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pinned, 0);
        conn.execute("UPDATE workspaces SET pinned=1 WHERE id='w1'", [])
            .unwrap();
        migrate(&conn).unwrap();
        let pinned: i64 = conn
            .query_row("SELECT pinned FROM workspaces WHERE id='w1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pinned, 1);
    }

    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("ccgui-next-db-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self, name: &str) -> std::path::PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn session_effort_record_round_trips_and_takes_the_newest() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
                 VALUES('omp', 's1', '/ws', 'f.jsonl', 1, 1, 'first message')",
                [],
            )
            .unwrap();
        // The join list_sessions runs: a session with no record has no effort.
        let read = || -> Option<String> {
            let conn = db.0.lock();
            conn.query_row(
                "SELECT e.effort FROM sessions s
                 LEFT JOIN session_efforts e ON e.engine = s.engine AND e.session_id = s.session_id
                 WHERE s.engine='omp' AND s.session_id='s1'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(read(), None, "no record yet");

        db.remember_session_effort("omp", "s1", "xhigh", 10)
            .unwrap();
        assert_eq!(read().as_deref(), Some("xhigh"), "the level survives");

        db.remember_session_effort("omp", "s1", "low", 20).unwrap();
        assert_eq!(read().as_deref(), Some("low"), "newest wins");

        // Out-of-order older write (e.g. a slower blocking task from an earlier
        // plugin/IPC call) must not clobber the newer choice.
        db.remember_session_effort("omp", "s1", "high", 15).unwrap();
        assert_eq!(read().as_deref(), Some("low"), "stale stamp is ignored");
    }

    #[test]
    fn session_provider_record_round_trips_and_takes_the_newest() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
                 VALUES('claude', 's1', '/ws', 'f.jsonl', 1, 1, 'first message')",
                [],
            )
            .unwrap();
        let read = || -> Option<String> {
            let conn = db.0.lock();
            conn.query_row(
                "SELECT p.provider_id FROM sessions s
                 LEFT JOIN session_providers p ON p.engine = s.engine AND p.session_id = s.session_id
                 WHERE s.engine='claude' AND s.session_id='s1'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(read(), None, "no record yet");

        db.remember_session_provider("claude", "s1", "chan-a", 10, false)
            .unwrap();
        assert_eq!(read().as_deref(), Some("chan-a"), "the channel survives");

        db.remember_session_provider("claude", "s1", "__local_settings_json__", 20, false)
            .unwrap();
        assert_eq!(
            read().as_deref(),
            Some("__local_settings_json__"),
            "newest wins"
        );

        db.remember_session_provider("claude", "s1", "stale-chan", 12, false)
            .unwrap();
        assert_eq!(
            read().as_deref(),
            Some("__local_settings_json__"),
            "stale stamp is ignored"
        );
    }

    #[test]
    fn session_provider_first_bind_is_insert_only_and_keeps_its_model() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();

        assert!(db
            .bind_session_provider_if_absent("claude", "s1", "chan-a", Some("chan-a/model"), 10)
            .unwrap());
        assert!(!db
            .bind_session_provider_if_absent("claude", "s1", "chan-b", Some("chan-b/model"), 20)
            .unwrap());

        let saved: (String, String, i64) = db
            .read()
            .query_row(
                "SELECT p.provider_id, m.model, m.updated_at
                 FROM session_providers p
                 LEFT JOIN session_models m ON m.engine=p.engine AND m.session_id=p.session_id
                 WHERE p.engine='claude' AND p.session_id='s1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(saved, ("chan-a".into(), "chan-a/model".into(), 10));
    }

    #[test]
    fn session_provider_explicit_choice_wins_before_a_stale_first_bind() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();

        db.remember_session_provider("claude", "s1", "chan-b", 20, false)
            .unwrap();
        db.remember_session_model("claude", "s1", "chan-b/model", 20)
            .unwrap();
        assert!(!db
            .bind_session_provider_if_absent("claude", "s1", "chan-a", Some("chan-a/model"), 10)
            .unwrap());

        let saved: (String, String) = db
            .read()
            .query_row(
                "SELECT p.provider_id, m.model
                 FROM session_providers p
                 LEFT JOIN session_models m ON m.engine=p.engine AND m.session_id=p.session_id
                 WHERE p.engine='claude' AND p.session_id='s1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(saved, ("chan-b".into(), "chan-b/model".into()));
    }

    #[test]
    fn session_provider_explicit_switch_can_overwrite_a_first_bind() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();

        assert!(db
            .bind_session_provider_if_absent("claude", "s1", "chan-a", Some("chan-a/model"), 10)
            .unwrap());
        db.remember_session_provider("claude", "s1", "chan-b", 20, true)
            .unwrap();

        let saved: (String, String, i64) = db
            .read()
            .query_row(
                "SELECT p.provider_id, m.model, m.updated_at
                 FROM session_providers p
                 LEFT JOIN session_models m ON m.engine=p.engine AND m.session_id=p.session_id
                 WHERE p.engine='claude' AND p.session_id='s1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(saved, ("chan-b".into(), "".into(), 20));
    }

    #[test]
    fn session_provider_late_first_bind_cannot_replace_the_winning_model() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();

        assert!(db
            .bind_session_provider_if_absent("omp", "s1", "chan-b", Some("chan-b/model"), 20)
            .unwrap());
        assert!(!db
            .bind_session_provider_if_absent("omp", "s1", "chan-a", Some("chan-a/model"), 30)
            .unwrap());

        let saved: (String, String, i64) = db
            .read()
            .query_row(
                "SELECT p.provider_id, m.model, m.updated_at
                 FROM session_providers p
                 LEFT JOIN session_models m ON m.engine=p.engine AND m.session_id=p.session_id
                 WHERE p.engine='omp' AND p.session_id='s1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(saved, ("chan-b".into(), "chan-b/model".into(), 20));
    }

    #[test]
    fn session_provider_first_bind_rolls_back_when_the_model_write_fails() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        db.0.lock()
            .execute_batch(
                "CREATE TEMP TRIGGER reject_model BEFORE INSERT ON session_models
                 BEGIN SELECT RAISE(ABORT, 'model write rejected'); END;",
            )
            .unwrap();

        let error = db
            .bind_session_provider_if_absent("claude", "s1", "chan-a", Some("a-model"), 10)
            .unwrap_err();
        assert!(error.contains("model write rejected"), "{error}");

        // A failed model insert must leave the provider slot available, too.
        assert!(db
            .bind_session_provider_if_absent("claude", "s1", "chan-b", None, 20)
            .unwrap());
    }

    #[test]
    fn session_provider_rejects_stale_writers_and_resets_even_a_later_old_model() {
        let scratch = Scratch::new();
        let path = scratch.path("app.db");
        let db = Db::open_at(&path).unwrap();
        let other = Db::open_at(&path).unwrap();
        assert!(db
            .bind_session_provider_if_absent("omp", "s", "A", None, 10)
            .unwrap());
        assert!(db
            .remember_model_for_provider("omp", "s", Some("A"), "old", 30)
            .unwrap());
        other
            .remember_session_provider("omp", "s", "B", 20, true)
            .unwrap();
        assert!(!db
            .remember_model_for_provider("omp", "s", Some("A"), "late", 40)
            .unwrap());
        assert!(!db
            .remember_model_for_provider("omp", "s", None, "unbound", 50)
            .unwrap());
        let read = || -> (String, String) {
            db.read()
                .query_row(
                    "SELECT provider_id, model FROM session_providers
                     JOIN session_models USING(engine, session_id)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
        };
        assert_eq!(read(), ("B".into(), "".into()));
        // A's write at 30 acquired the lock before the switch at 20.
        // B's own first pick at 25 must still beat that switch.
        assert!(other
            .remember_model_for_provider("omp", "s", Some("B"), "first-b", 25)
            .unwrap());
        assert_eq!(read(), ("B".into(), "first-b".into()));
        assert!(!other
            .remember_model_for_provider("omp", "s", Some("B"), "stale-b", 24)
            .unwrap());
        assert_eq!(read(), ("B".into(), "first-b".into()));
        assert!(other
            .remember_model_for_provider("omp", "s", Some("B"), "chosen", 60)
            .unwrap());
        other
            .0
            .lock()
            .execute_batch(
                "CREATE TEMP TRIGGER reject_reset BEFORE UPDATE ON session_models
                 BEGIN SELECT RAISE(ABORT, 'reset rejected'); END;",
            )
            .unwrap();
        let error = other
            .remember_session_provider("omp", "s", "C", 70, true)
            .unwrap_err();
        assert!(error.contains("reset rejected"));
        assert_eq!(read(), ("B".into(), "chosen".into()));
    }

    #[test]
    fn session_provider_first_bind_without_a_model_retires_the_unbound_selector() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        assert!(db
            .remember_model_for_provider("omp", "s", None, "legacy", 10)
            .unwrap());
        assert!(db
            .bind_session_provider_if_absent("omp", "s", "B", None, 20)
            .unwrap());
        let model: Option<String> = db
            .read()
            .query_row(
                "SELECT m.model FROM session_providers p
                 LEFT JOIN session_models m USING(engine, session_id)
                 WHERE p.engine='omp' AND p.session_id='s' AND p.provider_id='B'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(model, None);
    }

    #[test]
    fn session_provider_concurrent_first_bind_has_one_owner_and_one_matching_model() {
        let scratch = Scratch::new();
        let path = scratch.path("app.db");
        let a = Db::open_at(&path).unwrap();
        let b = Db::open_at(&path).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let bind = |db: &Db, channel: &str| {
            barrier.wait();
            db.bind_session_provider_if_absent("omp", "s", channel, Some(channel), 10)
                .unwrap()
        };
        let (won_a, won_b) = std::thread::scope(|s| {
            let first = s.spawn(|| bind(&a, "A"));
            let second = bind(&b, "B");
            (first.join().unwrap(), second)
        });
        assert_ne!(won_a, won_b);
        let saved: (String, String) = a
            .read()
            .query_row(
                "SELECT provider_id, model FROM session_providers
                 JOIN session_models USING(engine, session_id)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let winner = if won_a { "A" } else { "B" };
        assert_eq!(saved, (winner.into(), winner.into()));
    }

    #[test]
    fn session_model_record_round_trips_and_takes_the_newest() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
                 VALUES('omp', 's1', '/ws', 'f.jsonl', 1, 1, 'first message')",
                [],
            )
            .unwrap();
        // The join list_sessions runs: a session with no record has no model.
        let read = || -> Option<String> {
            let conn = db.0.lock();
            conn.query_row(
                "SELECT m.model FROM sessions s
                 LEFT JOIN session_models m ON m.engine = s.engine AND m.session_id = s.session_id
                 WHERE s.engine='omp' AND s.session_id='s1'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(read(), None, "no record yet");

        db.remember_session_model("omp", "s1", "agentrouter qunyou/deepseek-v4-flash", 10)
            .unwrap();
        assert_eq!(
            read().as_deref(),
            Some("agentrouter qunyou/deepseek-v4-flash"),
            "the provider-qualified id is what survives"
        );

        db.remember_session_model("omp", "s1", "薄荷/claude-opus-5", 20)
            .unwrap();
        assert_eq!(read().as_deref(), Some("薄荷/claude-opus-5"), "newest wins");

        db.remember_session_model("omp", "s1", "stale/model", 15)
            .unwrap();
        assert_eq!(
            read().as_deref(),
            Some("薄荷/claude-opus-5"),
            "stale stamp is ignored"
        );
    }

    #[test]
    fn session_model_survives_reopen_per_engine_and_session_in_any_write_order() {
        let scratch = Scratch::new();
        let path = scratch.path("app.db");
        let db = Db::open_at(&path).unwrap();
        // Three engines share one session id. OMP changes models, Claude
        // picks one explicitly, and Codex has no request-side model record.
        let writes = [
            ("omp", "old", 10),
            ("omp", "薄荷", 30),
            ("claude", "flash-code", 20),
        ];
        let orders = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        for (i, order) in orders.iter().enumerate() {
            let id = format!("s{i}");
            for engine in ["omp", "claude", "codex"] {
                db.0.lock()
                    .execute(
                        "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms)
                         VALUES(?1, ?2, '/ws', 'f.jsonl', 1, 1)",
                        [engine, &id],
                    )
                    .unwrap();
            }
            for &index in order {
                let (engine, model, stamp) = writes[index];
                db.remember_session_model(engine, &id, &format!("relay{i}/{model}"), stamp)
                    .unwrap();
            }
        }
        drop(db);

        let db = Db::open_at(&path).unwrap();
        for (i, order) in orders.iter().enumerate() {
            let id = format!("s{i}");
            for (engine, expected) in [
                ("omp", Some(format!("relay{i}/薄荷"))),
                ("claude", Some(format!("relay{i}/flash-code"))),
                ("codex", None),
            ] {
                let session = crate::history::reader::session_meta_by_id(&db, engine, &id)
                    .unwrap()
                    .unwrap();
                assert_eq!(session.model, expected, "{engine}/{id}, order {order:?}");
            }
        }
    }

    /// The stamp counter restarts with the process. A row stamped while the
    /// wall clock ran ahead must not make every later choice look stale once
    /// the clock is corrected and the app reopens the database.
    #[test]
    fn write_stamps_resume_above_stamps_already_on_disk() {
        let scratch = Scratch::new();
        let path = scratch.path("app.db");
        let read = |db: &Db| -> Option<String> {
            db.read()
                .query_row(
                    "SELECT model FROM session_models WHERE engine='omp' AND session_id='s1'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .unwrap()
        };
        {
            let db = Db::open_at(&path).unwrap();
            let clock_ran_an_hour_ahead = next_write_stamp() + 3_600_000_000;
            db.remember_session_model("omp", "s1", "fast-clock/model", clock_ran_an_hour_ahead)
                .unwrap();
            assert_eq!(read(&db).as_deref(), Some("fast-clock/model"));
        }

        let db = Db::open_at(&path).unwrap();
        db.remember_session_model("omp", "s1", "after-restart/model", next_write_stamp())
            .unwrap();
        assert_eq!(
            read(&db).as_deref(),
            Some("after-restart/model"),
            "a choice made after reopening wins over the fast-clock row"
        );
    }

    #[test]
    fn web_device_needs_approval_before_the_gate_lets_it_through() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();

        db.web_device_touch("d1", "iPhone Safari", 1_000).unwrap();
        let pending = db.web_device_get("d1").unwrap().unwrap();
        assert!(pending.approved_at.is_none(), "a fresh device is pending");
        assert_eq!(pending.user_agent, "iPhone Safari");

        assert!(db.web_device_approve("d1", 2_000).unwrap());
        let approved = db.web_device_get("d1").unwrap().unwrap();
        assert_eq!(approved.approved_at, Some(2_000));
        assert_eq!(
            approved.created_at, 1_000,
            "approval keeps the first-seen time"
        );

        assert!(db.web_device_revoke("d1").unwrap());
        assert!(
            db.web_device_get("d1").unwrap().is_none(),
            "revoked = forgotten"
        );
    }

    #[test]
    fn web_device_touch_keeps_approval_and_lists_approved_first() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();

        db.web_device_touch("old", "ua", 1).unwrap();
        db.web_device_approve("old", 2).unwrap();
        db.web_device_touch("new", "ua", 3).unwrap();

        // Polling again must not lose the approval, blank the UA, or reset
        // first-seen — the waiting page reloads every 2.5s.
        db.web_device_touch("old", "", 4).unwrap();
        let old = db.web_device_get("old").unwrap().unwrap();
        assert_eq!(old.approved_at, Some(2));
        assert_eq!(old.user_agent, "ua");
        assert_eq!(old.last_seen_at, 4);

        let listed = db.web_devices().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "old", "approved devices list first");
        assert_eq!(listed[1].id, "new");
    }

    fn list(db: &Db) -> Vec<(String, String, Option<i64>)> {
        let conn = db.0.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, path, sort_order FROM workspaces
                 ORDER BY sort_order IS NULL, sort_order",
            )
            .unwrap();
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    #[test]
    fn legacy_import_merges_order_and_runs_once() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        // Pre-existing registrations: one path shared with the legacy list
        // (keeps its new-app id), one the legacy list doesn't know.
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name, last_opened_at, sort_order)
                 VALUES('new-id-shared', '/ws/shared', 'shared-new-name', 100, 0)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO workspaces(id, path, name, last_opened_at, sort_order)
                 VALUES('new-id-extra', '/ws/extra', 'extra', 200, 1)",
                [],
            )
            .unwrap();
        }
        // Worktree children need real directories to survive the staleness
        // check: one valid, one orphaned (parent never imports).
        let child_dir = scratch.path("wt-child");
        let orphan_dir = scratch.path("wt-orphan");
        std::fs::create_dir_all(&child_dir).unwrap();
        std::fs::create_dir_all(&orphan_dir).unwrap();
        // Backslashes in a Windows path are invalid JSON escapes; serialize
        // the paths the way the legacy settings writer did so the fixture
        // parses on every platform.
        let json_path = |p: &std::path::Path| {
            serde_json::to_string(&p.display().to_string()).expect("json string")
        };
        let legacy = format!(
            r#"[
            {{"id":"legacy-grouped","name":"grouped-ws","path":"/ws/shared","kind":"main",
             "parentId":null,"settings":{{"sortOrder":2,"groupId":"g1"}}}},
            {{"id":"legacy-ungrouped","name":"ungrouped-ws","path":"/ws/ungrouped","kind":"main",
             "parentId":null,"settings":{{"sortOrder":null,"groupId":null}}}},
            {{"id":"legacy-child","name":"worktree-child","path":{child},"kind":"worktree",
             "parentId":"legacy-grouped","settings":{{"sortOrder":null,"groupId":null}}}},
            {{"id":"legacy-stale","name":"stale-child","path":"/ws/gone","kind":"worktree",
             "parentId":"legacy-grouped","settings":{{"sortOrder":null,"groupId":null}}}},
            {{"id":"legacy-orphan","name":"orphan-child","path":{orphan},"kind":"worktree",
             "parentId":"missing-parent","settings":{{"sortOrder":null,"groupId":null}}}}
        ]"#,
            child = json_path(&child_dir),
            orphan = json_path(&orphan_dir),
        );
        let legacy_path = scratch.path("workspaces.json");
        std::fs::write(&legacy_path, legacy).unwrap();

        import_legacy_workspaces_from(&db, &legacy_path).unwrap();
        let rows = list(&db);
        // Ungrouped first, then grouped, then the imported worktree child,
        // then new-app-only rows. Stale (dir gone) and orphan (parent
        // missing) children are skipped.
        assert_eq!(
            rows,
            vec![
                (
                    "legacy-ungrouped".to_string(),
                    "/ws/ungrouped".to_string(),
                    Some(0)
                ),
                (
                    "new-id-shared".to_string(),
                    "/ws/shared".to_string(),
                    Some(1)
                ),
                (
                    "legacy-child".to_string(),
                    child_dir.display().to_string(),
                    Some(2)
                ),
                ("new-id-extra".to_string(), "/ws/extra".to_string(), Some(3)),
            ]
        );
        // The child hangs under the parent's *db* id — the parent's legacy id
        // lost the ON CONFLICT keep to the pre-existing new-app row.
        {
            let conn = db.0.lock();
            let (kind, parent_id): (Option<String>, Option<String>) = conn
                .query_row(
                    "SELECT kind, parent_id FROM workspaces WHERE id='legacy-child'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(kind.as_deref(), Some("worktree"));
            assert_eq!(parent_id.as_deref(), Some("new-id-shared"));
        }

        // Second run is a no-op: a removal in the new app is not resurrected.
        {
            let conn = db.0.lock();
            conn.execute("DELETE FROM workspaces WHERE id='legacy-ungrouped'", [])
                .unwrap();
        }
        import_legacy_workspaces_from(&db, &legacy_path).unwrap();
        assert_eq!(list(&db).len(), 3);
    }

    #[test]
    fn legacy_import_without_legacy_file_only_sets_flag() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        import_legacy_workspaces_from(&db, &scratch.path("missing.json")).unwrap();
        assert!(list(&db).is_empty());
        let conn = db.0.lock();
        let flag: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key='legacy_workspaces_import_v1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(flag, "1");
    }
    #[test]
    fn plugin_kv_roundtrip_and_wipe() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        assert_eq!(db.plugin_kv_get("p1", "k").unwrap(), None);

        db.plugin_kv_set("p1", "k", &serde_json::json!({"n": 1}))
            .unwrap();
        db.plugin_kv_set("p1", "other", &serde_json::json!("s"))
            .unwrap();
        db.plugin_kv_set("p2", "k", &serde_json::json!(true))
            .unwrap();
        // Same key under another plugin is an independent row; overwrite wins.
        db.plugin_kv_set("p1", "k", &serde_json::json!({"n": 2}))
            .unwrap();
        assert_eq!(
            db.plugin_kv_get("p1", "k").unwrap(),
            Some(serde_json::json!({"n": 2}))
        );
        assert_eq!(
            db.plugin_kv_get("p2", "k").unwrap(),
            Some(serde_json::json!(true))
        );

        db.plugin_kv_delete("p1", "other").unwrap();
        assert_eq!(db.plugin_kv_get("p1", "other").unwrap(), None);

        db.plugin_kv_delete_all("p1").unwrap();
        assert_eq!(db.plugin_kv_get("p1", "k").unwrap(), None);
        assert_eq!(
            db.plugin_kv_get("p2", "k").unwrap(),
            Some(serde_json::json!(true))
        );
    }

    #[test]
    fn record_accepted_internal_frame_hash_invalidates_fts_stamp() {
        // The FTS stamp tracks only file stat + INDEX_VERSION; a newly
        // recorded identity must re-pend the session so frame text ingested
        // before the record is re-indexed hidden.
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title)
                 VALUES('claude', 's1', '/ws', 'f.jsonl', 10, 20, 'first message')",
                [],
            )
            .unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO fts_state(engine, session_id, file_size, file_mtime_ms, version, indexed_at)
                 VALUES('claude', 's1', 10, 20, '1', 30)",
                [],
            )
            .unwrap();
        assert!(db
            .record_accepted_internal_frame_hash("claude", "s1", &"a".repeat(64), "C:/repo")
            .unwrap());
        let remaining: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM fts_state WHERE engine='claude' AND session_id='s1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
        // A duplicate record changes nothing and must leave stamps alone.
        db.0.lock()
            .execute(
                "INSERT INTO fts_state(engine, session_id, file_size, file_mtime_ms, version, indexed_at)
                 VALUES('claude', 's1', 10, 20, '1', 30)",
                [],
            )
            .unwrap();
        assert!(!db
            .record_accepted_internal_frame_hash("claude", "s1", &"a".repeat(64), "C:/repo")
            .unwrap());
        let remaining: i64 = db
            .0
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM fts_state WHERE engine='claude' AND session_id='s1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 1);
        // A write failure between registration and invalidation must not
        // leave a new identity paired with a stale "current" stamp.
        db.0.lock().execute_batch(
            "CREATE TEMP TRIGGER block_invalidation BEFORE DELETE ON fts_state
             BEGIN SELECT RAISE(ABORT, 'simulated stamp failure'); END;",
        ).unwrap();
        let next = "b".repeat(64);
        assert!(db.record_accepted_internal_frame_hash("claude", "s1", &next, "C:/repo").is_err());
        assert!(!db.accepted_internal_frames("claude", "s1").unwrap().0.contains(&next));
        db.0.lock().execute_batch("DROP TRIGGER block_invalidation;").unwrap();
        assert!(db.record_accepted_internal_frame_hash("claude", "s1", &next, "C:/repo").unwrap());
    }

    #[test]
    fn accepted_internal_frames_are_deduplicated_and_signed_per_session() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        let first = "a".repeat(64);
        let second = "b".repeat(64);

        assert!(db
            .record_accepted_internal_frame_hash("claude", "s1", &first, "C:/repo")
            .unwrap());
        assert!(!db
            .record_accepted_internal_frame_hash("claude", "s1", &first, "C:/repo")
            .unwrap());
        assert!(db
            .record_accepted_internal_frame_hash("claude", "s1", &second, "C:/repo")
            .unwrap());

        let (hashes, signature) = db.accepted_internal_frames("claude", "s1").unwrap();
        assert_eq!(hashes, HashSet::from([first, second]));
        assert_eq!(signature, accepted_frame_set_signature(&hashes));

        // The scanner-facing index carries the same members and the same
        // per-session signature, so a reuse decision and a parse agree.
        let (index, table_signature) = db.accepted_internal_frame_index().unwrap();
        let indexed = index
            .get("claude")
            .and_then(|sessions| sessions.get("s1"))
            .expect("indexed session");
        assert_eq!(indexed.hashes, hashes);
        assert_eq!(indexed.signature, signature);
        assert!(!table_signature.is_empty());
        assert!(index.get("codex").is_none());
    }

    #[test]
    fn workspace_metadata_reuses_registered_uuid() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES('persistent-id', '/ws/project', 'project')",
                [],
            )
            .unwrap();
        }
        assert_eq!(
            db.workspace_metadata("/ws/project").unwrap(),
            Some(WorkspaceMetadata {
                id: "persistent-id".into(),
                path: "/ws/project".into(),
                name: Some("project".into()),
                git_branch: None,
                git_head: None,
                dirty: None,
            })
        );
        assert_eq!(db.workspace_metadata("/ws/missing").unwrap(), None);
    }

    #[test]
    fn workspace_metadata_includes_repository_facts_only_for_repositories() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        let repo_path = scratch.path("repo");
        let repo = git2::Repository::init(&repo_path).unwrap();
        std::fs::write(repo_path.join("tracked.txt"), "clean\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("tracked.txt")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = git2::Signature::now("test", "test@example.com").unwrap();
        let head = repo
            .commit(Some("HEAD"), &signature, &signature, "init", &tree, &[])
            .unwrap();
        let plain_path = scratch.path("plain");
        std::fs::create_dir(&plain_path).unwrap();
        {
            let conn = db.0.lock();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?3)",
                rusqlite::params!["repo-id", repo_path.to_string_lossy(), "repo"],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?3)",
                rusqlite::params!["plain-id", plain_path.to_string_lossy(), "plain"],
            )
            .unwrap();
        }

        let repository = serde_json::to_value(
            db.workspace_metadata(&repo_path.to_string_lossy())
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(repository["gitBranch"], repo.head().unwrap().shorthand().unwrap());
        assert_eq!(repository["gitHead"], head.to_string());
        assert_eq!(repository["dirty"], false);

        let plain = serde_json::to_value(
            db.workspace_metadata(&plain_path.to_string_lossy())
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(plain.get("gitBranch").is_none());
        assert!(plain.get("gitHead").is_none());
        assert!(plain.get("dirty").is_none());
    }

    #[test]
    fn next_write_stamp_is_strictly_monotonic_and_wal_checkpoint_succeeds() {
        let s1 = next_write_stamp();
        let s2 = next_write_stamp();
        let s3 = next_write_stamp();
        assert!(s1 < s2 && s2 < s3, "stamps must strictly increase: {s1}, {s2}, {s3}");

        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        db.plugin_kv_set("p1", "k", &serde_json::json!(1)).unwrap();
        let (_log, _checkpointed) = db.wal_checkpoint_passive().unwrap();
    }
    #[test]
    fn retired_usage_ledger_is_renamed_not_dropped() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE usage_ledger(id INTEGER PRIMARY KEY, ts INTEGER NOT NULL);
             CREATE INDEX idx_usage_ledger_ts ON usage_ledger(ts);
             INSERT INTO usage_ledger(ts) VALUES (1), (2);",
        )
        .unwrap();
        super::retire_usage_ledger(&conn).unwrap();
        super::retire_usage_ledger(&conn).unwrap(); // idempotent
        let kept: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_ledger_legacy", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, 2, "legacy rows stay recoverable");
        let old: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('usage_ledger', 'idx_usage_ledger_ts')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(old, 0);
    }
}
