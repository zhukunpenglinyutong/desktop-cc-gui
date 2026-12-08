use super::{hash, Db, ForkAnchor, Stamp, Turn, FILE_LIMIT, TURN_LIMIT};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const PHASE: &str = "tool-writes-v1";
const RETENTION: Duration = Duration::from_secs(30 * 24 * 3600);
const MAX_ROWS: usize = 512;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
static STORAGE: Mutex<()> = Mutex::new(());

#[derive(Deserialize, Serialize)]
pub(super) struct StoredTurn {
    pub(super) blob_id: Option<String>,
    pub(super) files: BTreeMap<String, StoredFile>,
    pub(super) incomplete: bool,
    pub(super) skipped: Vec<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct StoredFile {
    pub(super) before: Option<BlobSlice>,
    pub(super) after: Option<Stamp>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct BlobSlice {
    offset: u64,
    length: usize,
    mode: u32,
    hash: String,
}

fn now() -> i64 {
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
        CREATE INDEX IF NOT EXISTS turn_snapshots_age ON turn_snapshots(created_at);",
    )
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
    let root = turn.root().ok_or("snapshot workspace is missing")?;
    let key = scope(root, session_id);
    let _storage = STORAGE.lock();
    let mut conn = turn.db.0.lock();
    migrate(&conn).map_err(|error| error.to_string())?;
    if turn.files.is_empty() && !turn.incomplete {
        // An empty turn only needs a row to keep duplicate prompt offsets
        // aligned with an older undo.
        let exists = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM turn_snapshots WHERE engine=?1 AND session_id=?2 AND anchor_hash=?3 AND phase=?4)",
            params![turn.engine, key, turn.prompt_hash, PHASE],
            |row| row.get::<_, bool>(0),
        ).map_err(|error| error.to_string())?;
        if !exists {
            return Ok(());
        }
    }
    let mut before_bytes = Vec::new();
    let mut files = BTreeMap::new();
    for (path, file) in &turn.files {
        if file.before.as_ref().map(|(bytes, _)| hash(bytes))
            == file.after.as_ref().map(|stamp| stamp.hash.clone())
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
                before,
                after: file.after.clone(),
            },
        );
    }
    let mut skipped: Vec<_> = turn.skipped.iter().cloned().collect();
    skipped.sort();
    let blob_id = files
        .values()
        .any(|file| file.before.is_some())
        .then(|| uuid::Uuid::new_v4().to_string());
    let mut blob_path = None;
    if let Some(id) = &blob_id {
        let path = blob_file(home, id, true)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut blob = options.open(&path).map_err(|error| error.to_string())?;
        if let Err(error) = blob.write_all(&before_bytes).and_then(|_| blob.sync_all()) {
            drop(blob);
            let _ = fs::remove_file(&path);
            return Err(error.to_string());
        }
        blob_path = Some(path);
    }
    let data = StoredTurn {
        blob_id,
        files,
        skipped,
        incomplete: turn.incomplete,
    };
    let result = (|| {
        let manifest = serde_json::to_string(&data).map_err(|error| error.to_string())?;
        conn.execute(
            "INSERT INTO turn_snapshots(engine, session_id, anchor_hash, anchor_tail, phase, manifest_json, created_at)
             VALUES (?1, ?2, ?3,
                (SELECT COALESCE(MAX(anchor_tail), -1) + 1 FROM turn_snapshots
                 WHERE engine=?1 AND session_id=?2 AND anchor_hash=?3 AND phase=?4),
                ?4, ?5, ?6)",
            params![turn.engine, key, turn.prompt_hash, PHASE, manifest, now()],
        ).map_err(|error| error.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        if let Some(path) = blob_path {
            let _ = fs::remove_file(path);
        }
    } else if let Err(error) = prune_locked(&mut conn, home, now()) {
        eprintln!("[snapshot] could not prune old changes: {error}");
    }
    result
}

pub(super) fn load(
    db: &Db,
    home: &Path,
    root: &Path,
    engine: &str,
    session_id: &str,
    anchor: &ForkAnchor,
) -> Result<Option<StoredTurn>, String> {
    let _storage = STORAGE.lock();
    let conn = db.0.lock();
    migrate(&conn).map_err(|error| error.to_string())?;
    let row = conn
        .query_row(
            "SELECT manifest_json, created_at FROM turn_snapshots
         WHERE engine=?1 AND session_id=?2 AND anchor_hash=?3 AND phase=?4
         ORDER BY anchor_tail DESC LIMIT 1 OFFSET ?5",
            params![
                engine,
                scope(root, session_id),
                anchor.user_text_sha256.to_ascii_lowercase(),
                PHASE,
                anchor.tail_occurrence.unwrap_or(0)
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    let Some((json, _)) =
        row.filter(|(_, created)| *created >= now() - RETENTION.as_millis() as i64)
    else {
        return Ok(None);
    };
    let data: StoredTurn = serde_json::from_str(&json).map_err(|error| error.to_string())?;
    if let Some(id) = &data.blob_id {
        if !blob_file(home, id, false).is_ok_and(|path| path.is_file()) {
            return Ok(None);
        }
    }
    Ok(Some(data))
}

pub(super) fn prune(db: &Db, home: &Path) -> Result<(), String> {
    let _storage = STORAGE.lock();
    let mut conn = db.0.lock();
    migrate(&conn).map_err(|error| error.to_string())?;
    let clock = now();
    prune_locked(&mut conn, home, clock)?;
    prune_legacy_blobs(home, clock - RETENTION.as_millis() as i64);
    Ok(())
}

fn prune_locked(conn: &mut Connection, home: &Path, time: i64) -> Result<(), String> {
    let cutoff = time - RETENTION.as_millis() as i64;
    // Legacy workspace-wide snapshots are ineligible for restore. Retain the
    // previous format only until its existing entries age out.
    conn.execute(
        "DELETE FROM turn_snapshots WHERE phase != ?1 AND created_at < ?2",
        params![PHASE, cutoff],
    )
    .map_err(|error| error.to_string())?;
    let rows = {
        let mut stmt = conn.prepare(
            "SELECT rowid, manifest_json, created_at FROM turn_snapshots WHERE phase=?1 ORDER BY rowid DESC"
        ).map_err(|error| error.to_string())?;
        let rows = stmt
            .query_map([PHASE], |row| {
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
        let id = serde_json::from_str::<StoredTurn>(&json)
            .ok()
            .and_then(|row| row.blob_id);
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
