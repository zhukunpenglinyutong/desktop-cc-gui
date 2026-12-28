//! Codex renames live outside the rollout. A scan (including the stat fast
//! path) and the lightweight watcher use the same source precedence.
use crate::db::Db;
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

static TITLE_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// An app-server notification is only a hint. Re-read durable metadata so a
/// late event from an older connection cannot undo a more recent rename.
pub(crate) fn request_sync() {
    TITLE_CHANGED.notify_one();
}

type FileStamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> std::io::Result<FileStamp> {
    match path.metadata() {
        Ok(meta) => Ok(Some((meta.modified()?, meta.len()))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Sources {
    home: PathBuf,
    index: Result<FileStamp, ErrorKind>,
    state: Option<PathBuf>,
    sqlite: [FileStamp; 3],
}

impl Sources {
    fn probe(home: PathBuf) -> std::io::Result<Self> {
        let state = match crate::engine::codex_usage::state_databases(&home) {
            Ok(dbs) => dbs.into_iter().next().map(|(_, path)| path),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let sqlite = match &state {
            Some(path) => [
                stamp(path)?,
                stamp(&path.with_extension("sqlite-wal"))?,
                stamp(&path.with_extension("sqlite-shm"))?,
            ],
            None => [None; 3],
        };
        let index = stamp(&home.join("session_index.jsonl")).map_err(|e| e.kind());
        Ok(Self {
            home,
            index,
            state,
            sqlite,
        })
    }

    fn names(&self) -> rusqlite::Result<(HashMap<String, String>, bool)> {
        let mut names = HashMap::new();
        let index = match self.index {
            Ok(Some(_)) => read_index(&self.home.join("session_index.jsonl"), &mut names),
            Ok(None) => Ok(()),
            Err(error) => Err(error.into()),
        };
        // An unreadable legacy file must not hide modern names. Discard
        // partial entries and avoid falling back to auto titles until retry.
        if let Err(error) = &index {
            eprintln!("[history] Codex session index unavailable: {error}");
            names.clear();
        }
        if let Some(path) = &self.state {
            read_state(path, &mut names, index.is_ok())?;
        }
        Ok((names, index.is_ok()))
    }
}

fn display_name(raw: &str) -> Option<String> {
    let name = super::trim_context_start(raw).trim_end();
    // Never feed a cached, truncated injection back into a repaired title.
    // Preserve literal markup, emoji and spacing in explicit names.
    if name.starts_with("# AGENTS.md instructions")
        || name.starts_with("<INSTRUCTIONS>")
        || name.starts_with("</INSTRUCTIONS>")
        || name.starts_with("<environment_context>")
    {
        let clean = super::strip_title_noise(name);
        return (!clean.is_empty() && !clean.starts_with("# AGENTS.md instructions"))
            .then_some(clean);
    }
    (!name.is_empty()).then(|| name.to_owned())
}

/// The append-only index can contain multiple entries per ID. Ignore an
/// incomplete trailing record while a legacy CLI is appending.
fn read_index(path: &Path, names: &mut HashMap<String, String>) -> std::io::Result<()> {
    #[derive(serde::Deserialize)]
    struct Entry {
        id: String,
        thread_name: String,
    }
    for line in BufReader::new(std::fs::File::open(path)?).split(b'\n') {
        let line = line?;
        let Ok(entry) =
            serde_json::from_slice::<Entry>(line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&line))
        else {
            continue;
        };
        if let Some(name) = display_name(&entry.thread_name) {
            names.insert(entry.id, name);
        }
    }
    Ok(())
}

/// Read the newest schema only, with normal SQLite WAL visibility. Older
/// schemas lack name, and legacy rollouts can still use the JSONL index on
/// new CLIs. A generated title is a last resort, below either explicit name.
fn read_state(
    path: &Path,
    names: &mut HashMap<String, String>,
    allow_generated: bool,
) -> rusqlite::Result<()> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_millis(100))?;
    let mut columns = conn.prepare("PRAGMA table_info(threads)")?;
    let fields = columns
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has = |name: &str| fields.iter().any(|field| field == name);
    if !has("id") || !(has("name") || has("title")) {
        return Ok(());
    }
    let name = if has("name") { "name" } else { "NULL" };
    let title = if !allow_generated || !has("title") {
        "NULL"
    } else if has("first_user_message") {
        "NULLIF(title, first_user_message)"
    } else {
        "title"
    };
    let mut stmt = conn.prepare(&format!("SELECT id, {name}, {title} FROM threads"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        if let Some(name) = row
            .get::<_, Option<String>>(1)?
            .as_deref()
            .and_then(display_name)
        {
            names.insert(id, name);
        } else if !names.contains_key(&id) {
            if let Some(title) = row.get::<_, Option<String>>(2)? {
                let clean = super::strip_title_noise(&title);
                if !clean.is_empty() && !clean.starts_with("# AGENTS.md instructions") {
                    names.insert(id, super::truncate_chars(&clean, 80));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn owns_rollout(home: &Path, path: &Path) -> bool {
    path.starts_with(home.join("sessions")) || path.starts_with(home.join("archived_sessions"))
}

/// Called under SCAN_LOCK. Don't hold the app database lock while waiting
/// for an external writer. Leave GUI-only overrides and timestamps alone.
fn apply_names(db: &Db, home: &Path, names: HashMap<String, String>) -> rusqlite::Result<bool> {
    if names.is_empty() {
        return Ok(false);
    }
    let mut conn = db.0.lock();
    let tx = conn.transaction()?;
    let updates = {
        let mut stmt = tx.prepare(
            "SELECT session_id, file_path, native_title, title FROM sessions WHERE engine='codex'",
        )?;
        let mut rows = stmt.query([])?;
        let mut updates = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let Some(name) = names.get(&id) else { continue };
            if row.get::<_, Option<String>>(2)?.as_ref() == Some(name)
                && row.get::<_, String>(3)? == *name
            {
                continue;
            }
            if owns_rollout(home, Path::new(&row.get::<_, String>(1)?)) {
                updates.push((id, name));
            }
        }
        updates
    };
    for (id, name) in &updates {
        tx.execute(
            "UPDATE sessions SET title=?1, native_title=?1 WHERE engine='codex' AND session_id=?2",
            rusqlite::params![name, id],
        )?;
    }
    tx.commit()?;
    Ok(!updates.is_empty())
}

/// A busy state database must not block history or roll back to a stale
/// index. Only remember successful probes so the next poll retries failures.
fn refresh(db: &Db, previous: &mut HashMap<PathBuf, Sources>) -> Result<bool, String> {
    if crate::config::ensure_engine_enabled("codex").is_err() {
        previous.clear();
        return Ok(false);
    }
    let homes = super::discovery::codex_homes();
    previous.retain(|home, _| homes.contains(home));
    let mut changed = false;
    for home in homes {
        let source = match Sources::probe(home.clone()) {
            Ok(source) => source,
            Err(error) => {
                eprintln!("[history] Codex title metadata unavailable: {error}");
                continue;
            }
        };
        if previous.get(&home) == Some(&source) {
            continue;
        }
        match source.names() {
            Ok((names, complete)) => {
                changed |= apply_names(db, &home, names).map_err(|e| e.to_string())?;
                if complete {
                    previous.insert(home, source);
                } else {
                    previous.remove(&home);
                }
            }
            Err(error) => {
                previous.remove(&home);
                eprintln!("[history] Codex title sync deferred: {error}");
            }
        }
    }
    Ok(changed)
}

pub(super) fn sync(db: &Db) -> Result<bool, String> {
    refresh(db, &mut HashMap::new())
}

pub(crate) struct TitleWatcher(tauri::async_runtime::JoinHandle<()>);

impl TitleWatcher {
    pub(crate) fn stop(&self) {
        self.0.abort();
    }
}

pub(crate) fn watch(db: Arc<Db>, sink: Arc<crate::event_sink::EventSink>) -> TitleWatcher {
    TitleWatcher(tauri::async_runtime::spawn(async move {
        let mut previous = HashMap::new();
        loop {
            let notified = tokio::select! {
                _ = TITLE_CHANGED.notified() => true,
                _ = tokio::time::sleep(Duration::from_secs(5)) => false,
            };
            let db = db.clone();
            let result = tauri::async_runtime::spawn_blocking(move || {
                if notified {
                    previous.clear();
                }
                let _guard = super::scanner::SCAN_LOCK.lock();
                let changed = refresh(&db, &mut previous);
                (previous, changed)
            })
            .await;
            match result {
                Ok((sources, changed)) => {
                    previous = sources;
                    match changed {
                        Ok(true) => sink.emit_sessions_changed(),
                        Ok(false) => {}
                        Err(error) => eprintln!("[history] Codex title sync: {error}"),
                    }
                }
                Err(error) => {
                    eprintln!("[history] Codex title watcher: {error}");
                    previous = HashMap::new();
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::scanner::tests::{scratch_dir, HomeGuard};

    #[test]
    fn watcher_retries_busy_state_and_observes_wal_and_index_changes() -> Result<(), String> {
        let dir = scratch_dir("codex-title-watcher");
        let _home = HomeGuard::set(&dir);
        let home = dir.join(".codex");
        std::fs::create_dir_all(&home).unwrap();
        let db = Db::open_at(&dir.join("app.db")).unwrap();
        db.0.lock().execute(
            "INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms,title)
             VALUES ('codex','a','/ws',?1,0,0,'first')",
            [home.join("sessions/rollout-a.jsonl").to_string_lossy()],
        ).unwrap();
        let current = || {
            crate::history::reader::session_meta_by_id(&db, "codex", "a")
                .unwrap()
                .unwrap()
                .title
        };
        let index = home.join("session_index.jsonl");
        std::fs::write(&index, r#"{"id":"a","thread_name":"legacy"}"#).unwrap();
        let mut previous = HashMap::new();
        assert!(refresh(&db, &mut previous)?);
        assert_eq!(current(), "legacy");
        std::fs::write(&index, r#"{"id":"a","thread_name":"renamed legacy"}"#).unwrap();
        assert!(refresh(&db, &mut previous)?);
        assert_eq!(current(), "renamed legacy");

        let path = home.join("state_5.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "CREATE TABLE threads(id TEXT PRIMARY KEY, name TEXT);
             INSERT INTO threads VALUES('a','modern'); BEGIN EXCLUSIVE;",
            )
            .unwrap();
        assert!(!refresh(&db, &mut previous)?);
        assert_eq!(current(), "renamed legacy");
        assert!(!previous.contains_key(&home));
        writer
            .execute_batch("COMMIT; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
            .unwrap();
        assert!(refresh(&db, &mut previous)?);
        assert_eq!(current(), "modern");
        let before = stamp(&path).unwrap();
        writer
            .execute_batch("UPDATE threads SET name='WAL rename';")
            .unwrap();
        assert_eq!(stamp(&path).unwrap(), before);
        assert!(refresh(&db, &mut previous)?);
        assert_eq!(current(), "WAL rename");
        assert!(!refresh(&db, &mut previous)?);
        std::fs::remove_file(&index).unwrap();
        std::fs::create_dir(&index).unwrap();
        writer
            .execute_batch("UPDATE threads SET name='newer'")
            .unwrap();
        assert!(refresh(&db, &mut previous)?);
        assert_eq!(current(), "newer");
        assert!(!previous.contains_key(&home));
        drop(writer);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
        Ok(())
    }

    #[test]
    fn generated_titles_are_cleaned_and_legacy_names_still_win() {
        let dir = scratch_dir("codex-title-fallback");
        let writer = Connection::open(dir.join("state_5.sqlite")).unwrap();
        writer
            .execute_batch(
                "CREATE TABLE threads(id TEXT PRIMARY KEY, title TEXT, first_user_message TEXT);
             INSERT INTO threads VALUES
             ('a','generated','first'),
             ('b','</INSTRUCTIONS><environment_context>','first'),
             ('c','<INSTRUCTIONS>rules</INSTRUCTIONS>clean','first'),
             ('d','raw prompt','raw prompt');",
            )
            .unwrap();
        std::fs::write(dir.join("session_index.jsonl"),
            "\u{feff}{\"id\":\"a\",\"thread_name\":\"legacy\"}\n{\"id\":\"d\",\"thread_name\":\"</INSTRUCTIONS><environment_context>\"}\n").unwrap();
        let (names, complete) = Sources::probe(dir.clone()).unwrap().names().unwrap();
        assert!(complete);
        assert_eq!(
            names,
            HashMap::from([("a".into(), "legacy".into()), ("c".into(), "clean".into())])
        );
        drop(writer);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sync_names_and_renames_preserving_fallback_and_custom_titles() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!("ccgui-codex-names-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::Db::open_at(&dir.join("app.db")).map_err(|e| e.to_string())?;
        let index = dir.join("session_index.jsonl");
        let sync = || {
            let (names, complete) = Sources::probe(dir.clone()).unwrap().names().unwrap();
            assert!(complete);
            apply_names(&db, &dir, names).map_err(|e| e.to_string())
        };
        {
            let conn = db.0.lock();
            for (engine, id) in [("codex", "a"), ("codex", "b"), ("omp", "a")] {
                conn.execute(
                    "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title, custom_title, updated_at) VALUES(?1, ?2, '/ws', ?3, 10, 20, 'first message', 'local name', 30)",
                    rusqlite::params![engine, id, dir.join("sessions").join(format!("{engine}-{id}")).to_string_lossy()],
                ).map_err(|e| e.to_string())?;
            }
        }
        assert!(!sync()?);
        std::fs::write(
            &index,
            concat!(
                "{\"id\":\"a\",\"thread_name\":\"Old name\"}\n",
                "{\"id\":\"a\",\"thread_name\":\"查看飞书 Bug 7070571790\"}\n",
                "{\"id\":\"b\",\"thread_name\":\" \"}\n",
                "{invalid trailing record\n"
            ),
        )
        .unwrap();
        assert!(sync()?);
        assert!(!sync()?);
        {
            let conn = db.0.lock();
            let row: (String, String, i64) = conn.query_row(
                "SELECT title, custom_title, updated_at FROM sessions WHERE engine='codex' AND session_id='a'",
                [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).unwrap();
            assert_eq!(
                row,
                ("查看飞书 Bug 7070571790".into(), "local name".into(), 30)
            );
            let fallback: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE title='first message'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(fallback, 2);
        }
        // Only the external title index changes; no rollout needs reparsing.
        std::fs::write(&index, "{\"id\":\"a\",\"thread_name\":\"Renamed\"}\n").unwrap();
        assert!(sync()?);
        let title: String =
            db.0.lock()
                .query_row(
                    "SELECT title FROM sessions WHERE engine='codex' AND session_id='a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
        assert_eq!(title, "Renamed");
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
        Ok(())
    }
}
