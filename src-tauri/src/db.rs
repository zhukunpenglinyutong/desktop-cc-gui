use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};

mod legacy;
mod migration;
pub use legacy::import_legacy_workspaces_once;
use migration::migrate;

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

    /// Look up a registered workspace's identity without running any Git I/O.
    /// The boolean marks remote workspaces (e.g. WSL paths) that must not be
    /// probed on the local filesystem.
    fn workspace_identity(
        conn: &Connection,
        path: &str,
    ) -> Result<Option<(WorkspaceMetadata, bool)>, String> {
        let row = conn
            .query_row(
                "SELECT id, path, name, meta FROM workspaces WHERE path=?1",
                [path],
                |row| {
                    let meta: Option<String> = row.get(3)?;
                    Ok((
                        WorkspaceMetadata {
                            id: row.get(0)?,
                            path: row.get(1)?,
                            name: row.get(2)?,
                            git_branch: None,
                            git_head: None,
                            dirty: None,
                        },
                        remote_workspace_meta(meta.as_deref()),
                    ))
                },
            )
            .optional()
            .map_err(|error| error.to_string())?;
        Ok(row)
    }

    /// Return the persistent registration identity for an exact workspace path.
    pub fn workspace_metadata(&self, path: &str) -> Result<Option<WorkspaceMetadata>, String> {
        let Some((mut metadata, is_remote)) = Self::workspace_identity(&self.read(), path)? else {
            return Ok(None);
        };
        if !is_remote {
            if let Some(vcs) =
                crate::git::workspace_vcs_metadata(std::path::Path::new(&metadata.path))
            {
                apply_vcs_metadata(&mut metadata, vcs);
            }
        }
        Ok(Some(metadata))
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
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        // An older window can reselect A with reset_model=false after another
        // client saved B. A fork, however, copies the model before its first
        // provider assignment, so an absent owner is not a switch.
        let previous: Option<String> = tx
            .query_row(
                "SELECT provider_id FROM session_providers WHERE engine=?1 AND session_id=?2",
                rusqlite::params![engine, session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let changed = previous.as_deref().is_some_and(|id| id != provider_id);
        let written = tx.execute(
            "INSERT INTO session_providers(engine, session_id, provider_id, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(engine, session_id) DO UPDATE
                SET provider_id=excluded.provider_id, updated_at=excluded.updated_at
              WHERE excluded.updated_at >= session_providers.updated_at",
            rusqlite::params![engine, session_id, provider_id, now],
        )
        .map_err(|e| e.to_string())?;
        if written != 0 && (changed || reset_model) {
            Self::write_session_model(&tx, engine, session_id, "", now, changed)?;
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
fn apply_vcs_metadata(metadata: &mut WorkspaceMetadata, vcs: crate::git::WorkspaceVcsMetadata) {
    metadata.git_branch = vcs.git_branch;
    metadata.git_head = vcs.git_head;
    metadata.dirty = Some(vcs.dirty);
}

const WORKSPACE_REGISTRATION_TIMEOUT: &str = "workspace metadata lookup timed out";

/// Permission and registration are mandatory. Never return a cached identity
/// after a timeout. A stalled disk read can outlive the caller, so each worker
/// retains a permit until it actually finishes.
async fn workspace_registration<F>(
    db: std::sync::Arc<Db>,
    plugin_id: String,
    workspace_path: String,
    access_check: F,
    budget: std::time::Duration,
) -> Result<(WorkspaceMetadata, bool), String>
where
    F: FnOnce(&str) -> Result<(bool, bool, Vec<String>), String> + Send + 'static,
{
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let deadline = std::time::Instant::now() + budget;
    tokio::time::timeout_at(deadline.into(), async move {
        let permit = SLOTS.acquire().await.map_err(|e| e.to_string())?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if std::time::Instant::now() >= deadline {
                return Err(WORKSPACE_REGISTRATION_TIMEOUT.to_string());
            }
            let (enabled, quarantined, permissions) = access_check(&plugin_id)?;
            if !enabled {
                return Err(format!("{plugin_id}: plugin is disabled"));
            }
            if quarantined {
                return Err(format!("{plugin_id}: plugin is quarantined"));
            }
            if !permissions
                .iter()
                .any(|permission| permission == "workspace.metadata.read")
            {
                return Err(format!(
                    "{plugin_id}: missing workspace.metadata.read permission"
                ));
            }

            let reader =
                db.1.try_lock_until(deadline)
                    .ok_or(WORKSPACE_REGISTRATION_TIMEOUT)?;
            if std::time::Instant::now() >= deadline {
                return Err(WORKSPACE_REGISTRATION_TIMEOUT.to_string());
            }
            let trimmed = workspace_path.trim();
            Db::workspace_identity(&reader, trimmed)?
                .ok_or_else(|| format!("workspace is not registered: {trimmed}"))
        })
        .await
        .map_err(|error| error.to_string())?
    })
    .await
    .map_err(|_| WORKSPACE_REGISTRATION_TIMEOUT.to_string())?
}

async fn workspace_metadata_async<F>(
    db: std::sync::Arc<Db>,
    plugin_id: String,
    workspace_path: String,
    access_check: F,
) -> Result<WorkspaceMetadata, String>
where
    F: FnOnce(&str) -> Result<(bool, bool, Vec<String>), String> + Send + 'static,
{
    // Leave room for the 400 ms Git lookup and IPC within beforeTurn's 2 s limit.
    let (mut metadata, is_remote) = workspace_registration(
        db,
        plugin_id,
        workspace_path,
        access_check,
        std::time::Duration::from_secs(1),
    )
    .await?;

    if !is_remote {
        let path = std::path::PathBuf::from(&metadata.path);
        if let Some(vcs) = crate::git::workspace_vcs_metadata_cached(path).await {
            apply_vcs_metadata(&mut metadata, vcs);
        }
    }
    Ok(metadata)
}

#[tauri::command]
pub async fn workspace_metadata(
    db: tauri::State<'_, std::sync::Arc<Db>>,
    plugin_id: String,
    workspace_path: String,
) -> Result<WorkspaceMetadata, String> {
    workspace_metadata_async(
        std::sync::Arc::clone(db.inner()),
        plugin_id,
        workspace_path,
        crate::plugins::plugin_access,
    )
    .await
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

#[cfg(test)]
mod tests;
