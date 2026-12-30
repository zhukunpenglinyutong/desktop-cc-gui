use super::{hash, Db, PhysicalTarget, SnapshotAnchor, Stamp, Turn, FILE_LIMIT, TURN_LIMIT};
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const PHASE: &str = "transcript-tool-writes-v2";
const LEGACY_TOOL_PHASE: &str = "tool-writes-v1";
const RETENTION: Duration = Duration::from_secs(30 * 24 * 3600);
const MAX_ROWS: usize = 512;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
static STORAGE: Mutex<()> = Mutex::new(());

#[derive(Deserialize, Serialize)]
pub(super) struct StoredTurn {
    live_turn_id: String,
    #[serde(default)]
    transcript_evidence: Option<String>,
    #[serde(skip)]
    pub(super) transcript_timestamp: Option<String>,
    #[serde(default)]
    completed_before_start: Option<i64>,
    #[serde(default)]
    completed_revision: Option<i64>,
    #[serde(default)]
    path_evidence_complete: Option<bool>,
    #[serde(default)]
    touched_paths: Vec<String>,
    #[serde(default)]
    pub(super) targets: BTreeMap<String, PhysicalTarget>,
    #[serde(default)]
    reserved: Vec<String>,
    #[serde(skip)]
    revision_at_check: i64,
    pub(super) blob_id: Option<String>,
    pub(super) files: BTreeMap<String, StoredFile>,
    pub(super) incomplete: bool,
    pub(super) skipped: Vec<String>,
}

impl StoredTurn {
    fn paths_known(&self) -> bool {
        // A pre-identity manifest cannot exclude nested/aliased targets.
        self.path_evidence_complete.unwrap_or(!self.incomplete)
            && !self.targets.is_empty()
            && self
                .touched_paths
                .iter()
                .chain(self.files.keys())
                .chain(&self.skipped)
                .all(|path| self.targets.contains_key(path))
    }

    fn completed_before(&self, selected: &Self) -> bool {
        matches!(
            (self.completed_revision, selected.completed_before_start, selected.completed_revision),
            (Some(end), Some(boundary), Some(selected_end))
                if end > 0 && end <= boundary && boundary < selected_end
        )
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct StoredFile {
    #[serde(default)]
    before_security: Option<super::Security>,
    pub(super) before: Option<BlobSlice>,
    pub(super) after: Option<Stamp>,
}

impl StoredFile {
    pub(super) fn security_supported(&self) -> bool {
        if self.before.is_none() {
            return self.after.is_some();
        }
        self.before_security.as_ref().is_some_and(|proof| {
            #[cfg(unix)]
            let supported = proof.policy == "unix-mode"
                && self.before.as_ref().is_some_and(|b| b.mode <= 0o777);
            #[cfg(windows)]
            let supported = proof.policy.len() == 64
                && proof.policy.bytes().all(|c| c.is_ascii_hexdigit())
                && self.before.as_ref().is_some_and(|b| b.mode <= 1);
            supported && super::current_owner().is_ok_and(|owner| owner == proof.owner)
        })
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct BlobSlice {
    offset: u64,
    length: usize,
    mode: u32,
    hash: String,
}

pub(super) fn now() -> i64 {
    UNIX_EPOCH.elapsed().map_or(0, |age| age.as_millis() as i64)
}

fn scope(root: &Path, session_id: &str) -> String {
    format!("{}:{session_id}", hash(root.as_os_str().as_encoded_bytes()))
}

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS turn_snapshots(
            engine TEXT NOT NULL, session_id TEXT NOT NULL, anchor_hash TEXT NOT NULL,
            anchor_tail INTEGER NOT NULL, phase TEXT NOT NULL, manifest_json TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY(engine, session_id, anchor_hash, anchor_tail, phase)
        );
        CREATE INDEX IF NOT EXISTS turn_snapshots_age ON turn_snapshots(created_at);
        CREATE TABLE IF NOT EXISTS turn_snapshot_clock(
            id INTEGER PRIMARY KEY CHECK(id = 1), revision INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS turn_snapshot_pending(id TEXT PRIMARY KEY);",
    )
}

// Only the first mutation of a run needs a durable intent. No file names,
// prompt or file data are needed to recognize an interrupted observation.
pub(super) fn begin(db: &Db, id: &str) -> rusqlite::Result<()> {
    let conn = db.0.lock();
    migrate(&conn)?;
    durable(&conn, || {
        conn.execute("INSERT INTO turn_snapshot_pending VALUES(?1)", [id])
    })?;
    Ok(())
}

fn durable<T>(
    conn: &Connection,
    write: impl FnOnce() -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    // This DB normally uses WAL/NORMAL. Restore the connection setting
    // even when a statement fails.
    let previous: i64 = conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    let result = write();
    conn.pragma_update(None, "synchronous", previous)?;
    result
}

const ADVANCE: &str = "INSERT INTO turn_snapshot_clock(id, revision) VALUES(1, 1)
    ON CONFLICT(id) DO UPDATE SET revision=revision+1 RETURNING revision";

// Called under RESTORE. Live runs provide path-specific evidence in memory.
// Fold abandoned intents into one missing revision, so earlier selections
// stay blocked after recovery and the pending set cannot grow across boots.
fn recover(db: &Db) -> rusqlite::Result<()> {
    let active: HashSet<_> = super::active_turns()
        .into_iter()
        .filter_map(|turn| turn.lock().evidence_id.clone())
        .collect();
    let conn = db.0.lock();
    migrate(&conn)?;
    let abandoned = conn
        .prepare("SELECT id FROM turn_snapshot_pending")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|id| !active.contains(id))
        .collect::<Vec<_>>();
    if abandoned.is_empty() {
        return Ok(());
    }
    durable(&conn, || {
        let tx = conn.unchecked_transaction()?;
        tx.query_row(ADVANCE, [], |_| Ok(()))?;
        for id in abandoned {
            tx.execute("DELETE FROM turn_snapshot_pending WHERE id=?1", [id])?;
        }
        tx.commit()
    })
}

// Read the last committed finish *before* launching the tool process. A run
// can report changes after the fact, so two overlapping runs have no reliable
// mutation order. A durable counter survives restarts, pruning and clock skew.
pub(super) fn completed_revision(db: &Db) -> Option<i64> {
    fn read(conn: &Connection) -> rusqlite::Result<Option<i64>> {
        let initialized: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='turn_snapshot_clock')",
            [],
            |row| row.get(0),
        )?;
        if !initialized {
            return Ok(None);
        }
        conn.query_row("SELECT max(revision) FROM turn_snapshot_clock", [], |row| {
            row.get(0)
        })
    }
    match read(&db.read()) {
        Ok(revision) => revision,
        Err(error) => {
            eprintln!("[snapshot] could not establish turn ordering: {error}");
            None
        }
    }
}

fn storage_dir(home: &Path, relative: &str, create: bool) -> Result<PathBuf, String> {
    let path = home.join(relative);
    if create {
        fs::create_dir_all(&path).map_err(|error| error.to_string())?;
    }
    let home = dunce::canonicalize(home).map_err(|error| error.to_string())?;
    let actual = dunce::canonicalize(&path).map_err(|error| error.to_string())?;
    if actual != home.join(relative) {
        return Err("snapshot storage is redirected".into());
    }
    Ok(actual)
}

fn blob_file(home: &Path, id: &str, create_dir: bool) -> Result<PathBuf, String> {
    if uuid::Uuid::parse_str(id).is_err() {
        return Err("invalid snapshot blob id".into());
    }
    storage_dir(home, "turn-snapshot-blobs", create_dir).map(|dir| dir.join(format!("{id}.bin")))
}

pub(super) fn read_blob(
    home: &Path,
    id: &Option<String>,
    slice: Option<BlobSlice>,
) -> Result<Option<(Vec<u8>, u32)>, String> {
    let Some(slice) = slice else {
        return Ok(None);
    };
    if slice.length > FILE_LIMIT
        || slice.offset.saturating_add(slice.length as u64) > TURN_LIMIT as u64
    {
        return Err("invalid snapshot blob range".into());
    }
    let path = blob_file(home, id.as_deref().ok_or("snapshot blob missing")?, false)?;
    if fs::symlink_metadata(&path).is_ok_and(|meta| super::reparse_point(&meta) || !meta.is_file())
    {
        return Err("snapshot blob is not a regular file".into());
    }
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = vec![0; slice.length];
    file.seek(SeekFrom::Start(slice.offset))
        .and_then(|_| file.read_exact(&mut bytes))
        .map_err(|error| error.to_string())?;
    if hash(&bytes) != slice.hash {
        return Err("snapshot blob changed".into());
    }
    Ok(Some((bytes, slice.mode)))
}

pub(super) fn save(turn: &Turn, session_id: &str, home: &Path) -> Result<(), String> {
    if turn.touched_paths.is_empty() && turn.path_evidence_complete && !turn.incomplete {
        return Ok(());
    }
    // A turn that touched files but could not be uniquely matched to a
    // transcript turn still invalidates older snapshots for those paths.
    // Give that observation its own key; it contains no reversible files.
    let turn_key = if session_id.is_empty() {
        None
    } else {
        super::captured_turn_key(turn, session_id)
    };
    let key = scope(turn.root().unwrap_or(&turn.workspace), session_id);
    let _storage = STORAGE.lock();
    let mut conn = turn.db.0.lock();
    migrate(&conn).map_err(|error| error.to_string())?;
    // Advance the clock independently. If the following insert fails, the
    // missing revision makes all overlapping/older selections ineligible.
    // Publish a small evidence-only row BEFORE attempting the backup. A
    // crash, short write, or unavailable blob store cannot erase this touch.
    let revision: i64 = durable(&conn, || {
        let tx = conn.unchecked_transaction()?;
        let revision = tx.query_row(ADVANCE, [], |row| row.get(0))?;
        if let Some(id) = &turn.evidence_id {
            tx.execute("DELETE FROM turn_snapshot_pending WHERE id=?1", [id])?;
        }
        tx.commit()?;
        Ok(revision)
    })
    .map_err(|error| error.to_string())?;
    let mut touched_paths: Vec<_> = turn.touched_paths.iter().cloned().collect();
    touched_paths.sort();
    let mut data = StoredTurn {
        live_turn_id: turn.live_turn_id.clone(),
        transcript_evidence: turn_key.as_ref().map(|(_, evidence)| evidence.clone()),
        transcript_timestamp: None,
        completed_before_start: turn.completed_before_start,
        completed_revision: Some(revision),
        path_evidence_complete: Some(turn.path_evidence_complete),
        touched_paths,
        targets: turn.targets.clone(),
        reserved: vec![],
        revision_at_check: 0,
        blob_id: None,
        files: BTreeMap::new(),
        skipped: vec![],
        incomplete: true,
    };
    let manifest = serde_json::to_string(&data).map_err(|error| error.to_string())?;
    let anchor = turn_key
        .as_ref()
        .map(|(key, _)| key.clone())
        .unwrap_or_else(|| format!("unattributed:{}", uuid::Uuid::new_v4()));
    conn.execute(
        "INSERT INTO turn_snapshots(engine, session_id, anchor_hash, anchor_tail, phase, manifest_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![turn.engine, key, anchor, revision, PHASE, manifest, now()],
    ).map_err(|error| error.to_string())?;
    let row = conn.last_insert_rowid();
    let result = save_backup(&conn, row, turn, turn_key.is_some(), home, &mut data);
    if let Err(error) = prune_locked(&mut conn, home, now()) {
        eprintln!("[snapshot] could not prune old changes: {error}");
    }
    result
}

fn save_backup(
    conn: &Connection,
    row: i64,
    turn: &Turn,
    attributed: bool,
    home: &Path,
    data: &mut StoredTurn,
) -> Result<(), String> {
    let mut before_bytes = Vec::new();
    let mut files = BTreeMap::new();
    for (path, file) in turn
        .files
        .iter()
        .filter(|_| attributed && turn.path_evidence_complete)
    {
        if file
            .before
            .as_ref()
            .map(|(bytes, mode)| (hash(bytes), *mode))
            == file
                .after
                .as_ref()
                .map(|stamp| (stamp.hash.clone(), stamp.mode))
        {
            continue;
        }
        let before = file.before.as_ref().map(|(bytes, mode)| {
            let offset = before_bytes.len() as u64;
            before_bytes.extend_from_slice(bytes);
            BlobSlice {
                offset,
                length: bytes.len(),
                mode: *mode,
                hash: hash(bytes),
            }
        });
        files.insert(
            path.clone(),
            StoredFile {
                before_security: file.before_security.clone(),
                before,
                after: file.after.clone(),
            },
        );
    }
    let mut skipped: Vec<_> = turn.skipped.iter().cloned().collect();
    if !turn.path_evidence_complete {
        skipped.extend(turn.files.keys().cloned());
    }
    skipped.sort();
    skipped.dedup();
    let blob_id = files
        .values()
        .any(|file| file.before.is_some())
        .then(|| uuid::Uuid::new_v4().to_string());
    let mut blob_path = None;
    if let Some(id) = &blob_id {
        let path = blob_file(home, id, true)?;
        let mut blob = super::private_file(&path).map_err(|error| error.to_string())?;
        if let Err(error) = blob.write_all(&before_bytes).and_then(|_| blob.sync_all()) {
            drop(blob);
            let _ = fs::remove_file(&path);
            return Err(error.to_string());
        }
        blob_path = Some(path);
    }
    data.blob_id = blob_id;
    data.files = files;
    data.skipped = skipped;
    data.incomplete = turn.incomplete;
    let result =
        serde_json::to_string(data)
            .map_err(|error| error.to_string())
            .and_then(|manifest| {
                match conn.execute(
            "UPDATE turn_snapshots SET manifest_json=?1 WHERE rowid=?2 AND anchor_tail=?3",
            params![manifest, row, data.completed_revision],
        ).map_err(|error| error.to_string())? {
            1 => Ok(()),
            _ => Err("snapshot was pruned before backup completed".into()),
        }
            });
    if result.is_err() {
        if let Some(path) = blob_path {
            let _ = fs::remove_file(path);
        }
    }
    result
}

pub(super) fn load(
    db: &Db,
    home: &Path,
    root: &Path,
    engine: &str,
    session_id: &str,
    anchor: &SnapshotAnchor,
) -> Result<Option<StoredTurn>, String> {
    recover(db).map_err(|e| e.to_string())?;
    let prompt_hash = anchor.user_text_sha256.to_ascii_lowercase();
    let native_key = match (&anchor.live_turn_id, &anchor.transcript_timestamp) {
        (Some(_), None) => None,
        (None, Some(timestamp)) => Some(super::transcript_key(timestamp, &prompt_hash)),
        _ => return Ok(None),
    };
    let (rowid, turn_key, json): (i64, String, String) = {
        let _storage = STORAGE.lock();
        let conn = db.0.lock();
        let mut statement = conn
            .prepare(
                "SELECT rowid, anchor_hash, manifest_json FROM turn_snapshots
             WHERE engine=?1 AND session_id=?2 AND phase=?3 AND created_at>=?4
             AND (anchor_hash=?5 OR json_extract(manifest_json, '$.live_turn_id')=?6)
             LIMIT 2",
            )
            .map_err(|error| error.to_string())?;
        let mut rows = statement
            .query(params![
                engine,
                scope(root, session_id),
                PHASE,
                now() - RETENTION.as_millis() as i64,
                native_key,
                anchor.live_turn_id
            ])
            .map_err(|error| error.to_string())?;
        let Some(row) = rows.next().map_err(|error| error.to_string())? else {
            return Ok(None);
        };
        let result = (
            row.get(0).map_err(|error| error.to_string())?,
            row.get(1).map_err(|error| error.to_string())?,
            row.get(2).map_err(|error| error.to_string())?,
        );
        if rows.next().map_err(|error| error.to_string())?.is_some() {
            return Ok(None);
        }
        result
    };
    let turns = super::transcript_turns(db, engine, session_id, None, &HashSet::new())?;
    let Some(selected) = super::matching_transcript_turn(&turns, &turn_key, &prompt_hash) else {
        return Ok(None);
    };
    let mut data: StoredTurn = serde_json::from_str(&json).map_err(|error| error.to_string())?;
    // Old manifests still invalidate overlapping writes. They cannot prove
    // that the recorded tool calls still belong to this transcript row.
    if data.transcript_evidence.is_none() || data.transcript_evidence != selected.evidence {
        return Ok(None);
    }
    data.transcript_timestamp = selected.timestamp.clone();
    // All roots share one revision clock. Compare physical entries even
    // across sessions, nested workspaces, and aliases. A single read
    // transaction pins the clock, retention coverage and competing rows.
    let _storage = STORAGE.lock();
    let mut conn = db.0.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let start = data.completed_before_start.unwrap_or(0);
    let (revision, retained): (i64, i64) = tx
        .query_row(
            "SELECT coalesce((SELECT revision FROM turn_snapshot_clock WHERE id=1),0),
                count(DISTINCT anchor_tail)
         FROM turn_snapshots WHERE phase=?1 AND anchor_tail>?2",
            params![PHASE, start],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|e| e.to_string())?;
    data.revision_at_check = revision;
    let eligible = data.paths_known()
        && data
            .completed_revision
            .is_some_and(|end| start >= 0 && start < end && end <= revision)
        && revision.checked_sub(start) == Some(retained);
    if !eligible {
        data.incomplete = true;
        data.skipped
            .extend(std::mem::take(&mut data.files).into_keys());
    }
    for path in &data.reserved {
        if data.files.remove(path).is_some() {
            data.skipped.push(path.clone());
        }
    }
    if !data.files.is_empty() {
        let mut stmt = tx
            .prepare(
                "SELECT manifest_json FROM turn_snapshots WHERE rowid<>?1 AND phase IN (?2, ?3)",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![rowid, PHASE, LEGACY_TOOL_PHASE], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            if data.files.is_empty() {
                break;
            }
            let json = row.map_err(|e| e.to_string())?;
            let other = serde_json::from_str::<StoredTurn>(&json).ok();
            if other
                .as_ref()
                .is_some_and(|other| other.completed_before(&data))
            {
                continue;
            }
            let known = other.filter(StoredTurn::paths_known);
            data.incomplete |= known.is_none();
            data.files.retain(|path, _| {
                if known.as_ref().is_none_or(|other| {
                    other
                        .targets
                        .values()
                        .any(|target| data.targets[path].overlaps(target))
                }) {
                    data.skipped.push(path.clone());
                    false
                } else {
                    true
                }
            });
        }
    }
    data.skipped.sort();
    data.skipped.dedup();
    if let Some(id) = &data.blob_id {
        if !blob_file(home, id, false).is_ok_and(|path| path.is_file()) {
            return Ok(None);
        }
    }
    Ok(Some(data))
}

// A reservation is final, even if the process dies between COMMIT and
// publication. Never infer that the operation can be repeated from absence.
// The application lock serializes observations, finishes and pruning; the
// SQL predicates also reject another connection's stale confirmation.
pub(super) fn reserve(db: &Db, saved: &StoredTurn, path: &str) -> Result<(), String> {
    let _storage = STORAGE.lock();
    let conn = db.0.lock();
    let result = durable(&conn, || {
        conn.execute(
        "UPDATE turn_snapshots SET manifest_json=json_insert(manifest_json, '$.reserved[#]', ?1)
         WHERE phase=?2 AND anchor_tail=?3 AND json_extract(manifest_json,'$.live_turn_id')=?4
           AND json_type(manifest_json, '$.reserved')='array'
           AND NOT EXISTS (SELECT 1 FROM json_each(manifest_json,'$.reserved') WHERE value=?1)
           AND (SELECT revision FROM turn_snapshot_clock WHERE id=1)=?5",
        params![path, PHASE, saved.completed_revision, saved.live_turn_id, saved.revision_at_check],
    )
    });
    match result.map_err(|e| e.to_string())? {
        1 => Ok(()),
        _ => Err("snapshot no longer available".into()),
    }
}

pub(super) fn prune(db: &Db, home: &Path) -> Result<(), String> {
    let _restore = super::RESTORE.lock();
    recover(db).map_err(|e| e.to_string())?;
    let _storage = STORAGE.lock();
    let mut conn = db.0.lock();
    let clock = now();
    prune_locked(&mut conn, home, clock)?;
    prune_legacy_blobs(home, clock - RETENTION.as_millis() as i64);
    Ok(())
}

fn prune_locked(conn: &mut Connection, home: &Path, time: i64) -> Result<(), String> {
    let cutoff = time - RETENTION.as_millis() as i64;
    // Legacy snapshots are ineligible for restore. Keep their existing
    // retention, including blob cleanup for the older tool-based phase.
    conn.execute(
        "DELETE FROM turn_snapshots WHERE phase NOT IN (?1, ?2) AND created_at < ?3",
        params![PHASE, LEGACY_TOOL_PHASE, cutoff],
    )
    .map_err(|error| error.to_string())?;
    let rows = {
        let mut stmt = conn.prepare(
            "SELECT rowid, manifest_json, created_at FROM turn_snapshots WHERE phase IN (?1, ?2) ORDER BY rowid DESC"
        ).map_err(|error| error.to_string())?;
        let rows = stmt
            .query_map([PHASE, LEGACY_TOOL_PHASE], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| error.to_string())?
    };
    let tx = conn.transaction().map_err(|error| error.to_string())?;
    let mut retained = HashSet::new();
    let mut removed = Vec::new();
    let mut bytes = 0u64;
    let mut over_budget = false;
    for (index, (rowid, json, created)) in rows.into_iter().enumerate() {
        let id = serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|row| row["blob_id"].as_str().map(str::to_owned));
        let length = id
            .as_deref()
            .and_then(|id| blob_file(home, id, false).ok())
            .and_then(|path| fs::symlink_metadata(path).ok())
            .map_or(0, |meta| meta.len());
        bytes = bytes.saturating_add(length);
        over_budget |= bytes > MAX_BYTES;
        if created < cutoff || index >= MAX_ROWS || over_budget {
            tx.execute("DELETE FROM turn_snapshots WHERE rowid=?1", [rowid])
                .map_err(|error| error.to_string())?;
            if let Some(id) = id {
                removed.push(id);
            }
        } else if let Some(id) = id {
            retained.insert(id);
        }
    }
    tx.commit().map_err(|error| error.to_string())?;
    for id in removed {
        if let Ok(path) = blob_file(home, &id, false) {
            let _ = fs::remove_file(path);
        }
    }
    if let Ok(dir) = storage_dir(home, "turn-snapshot-blobs", false) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".bin")) {
                    if uuid::Uuid::parse_str(id).is_ok()
                        && !retained.contains(id)
                        && old_file(&entry, cutoff)
                    {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
    Ok(())
}

// Older builds stored a hash per workspace file in a separate directory.
// Those files cannot prove which tool performed a write. Remove expired
// legacy blobs in bounded batches without following directory links.
fn prune_legacy_blobs(home: &Path, cutoff: i64) {
    let Ok(dir) = storage_dir(home, "snapshots/blobs", false) else {
        return;
    };
    let Ok(prefixes) = fs::read_dir(dir) else {
        return;
    };
    let mut removal_budget = 256;
    for prefix in prefixes.flatten().take(256) {
        let prefix_name = prefix.file_name();
        let Some(prefix_name) = prefix_name.to_str() else {
            continue;
        };
        if prefix_name.len() != 2
            || !prefix_name.bytes().all(|b| b.is_ascii_hexdigit())
            || !fs::symlink_metadata(prefix.path())
                .is_ok_and(|meta| meta.is_dir() && !super::reparse_point(&meta))
        {
            continue;
        }
        let Ok(entries) = fs::read_dir(prefix.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let hash = name.split_once(".tmp-").map_or(name, |(hash, _)| hash);
            if hash.len() == 64
                && hash.starts_with(prefix_name)
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && old_file(&entry, cutoff)
                && fs::remove_file(entry.path()).is_ok()
            {
                removal_budget -= 1;
                if removal_budget == 0 {
                    return;
                }
            }
        }
    }
}

fn old_file(entry: &fs::DirEntry, cutoff: i64) -> bool {
    entry.metadata().is_ok_and(|meta| {
        meta.is_file()
            && !super::reparse_point(&meta)
            && meta
                .modified()
                .unwrap_or(SystemTime::now())
                .duration_since(UNIX_EPOCH)
                .is_ok_and(|age| (age.as_millis() as i64) < cutoff)
    })
}
