use super::cached_session;
use rusqlite::OptionalExtension;
use serde::Serialize;
use std::{
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionReference {
    engine: String,
    pub(super) session_id: String,
    title: String,
    pub(super) file_path: PathBuf,
    pub(super) exported: bool,
}

fn readable_transcript(engine: &str, path: &Path) -> bool {
    use std::io::Read;

    // These formats store message bodies separately from the indexed file.
    if matches!(engine, "agy" | "opencode") || !path.is_absolute() || !path.is_file() {
        return false;
    }
    if !matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("jsonl" | "ndjson" | "json" | "txt" | "md")
    ) {
        return false;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(8192).read_to_end(&mut bytes))
        .is_ok_and(|count| count > 0)
        && !bytes.contains(&0)
        && std::str::from_utf8(&bytes).map_or_else(|error| error.error_len().is_none(), |_| true)
}

fn write_reference_messages(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    path: Option<&Path>,
    output: &mut ReferenceWriter,
) -> Result<bool, String> {
    if let Some(path) = path {
        let (frames, signature) = db.accepted_internal_frames(engine, session_id)?;
        // Force a fresh read: a SQLite WAL write can leave the main file's
        // stat unchanged, and multipart transcripts have the same issue.
        if let Ok(history) = cached_session(engine, path, &frames, &signature, true) {
            let mut count = 0;
            for row in &history.parsed.messages {
                if matches!(row.role.as_str(), "user" | "assistant" | "tool") {
                    output.message(&row.role, &row.text)?;
                    if !row.images.is_empty() {
                        output.message("attachments", &format!("{} image(s)", row.images.len()))?;
                    }
                    count += 1;
                    if output.truncated {
                        break;
                    }
                }
            }
            if count > 0 {
                return Ok(true);
            }
        }
    }
    let conn = db.read();
    let mut stmt = conn.prepare(
        "SELECT role, text FROM session_messages WHERE engine=?1 AND session_id=?2 ORDER BY seq, id",
    ).map_err(|error| error.to_string())?;
    let mut rows = stmt
        .query(rusqlite::params![engine, session_id])
        .map_err(|error| error.to_string())?;
    let mut count = 0;
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        let (role, text): (String, String) = (
            row.get(0).map_err(|error| error.to_string())?,
            row.get(1).map_err(|error| error.to_string())?,
        );
        output.message(&role, &text)?;
        count += 1;
        if output.truncated {
            break;
        }
    }
    Ok(count > 0)
}

#[derive(Debug, serde::Deserialize)]
pub struct ReferenceMessage {
    pub(super) role: String,
    pub(super) text: String,
}

pub(super) fn resolve_session_reference_blocking(
    db: &crate::db::Db,
    app_home: &Path,
    engine: String,
    session_id: String,
    workspace_path: &str,
    title: Option<String>,
    live_messages: &[ReferenceMessage],
) -> Result<SessionReference, String> {
    let meta = db
        .read()
        .query_row(
            "SELECT file_path, COALESCE(NULLIF(custom_title, ''), NULLIF(title, ''))
         FROM sessions WHERE engine=?1 AND session_id=?2",
            rusqlite::params![&engine, &session_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    let title = meta
        .as_ref()
        .and_then(|(_, title)| title.clone())
        .or_else(|| title.filter(|title| !title.trim().is_empty()))
        .unwrap_or_else(|| session_id.clone());
    let mut source = meta
        .as_ref()
        .filter(|(path, _)| !path.is_empty())
        .map(|(path, _)| PathBuf::from(path));
    if source
        .as_ref()
        .is_none_or(|path| super::super::stat_signature(path).is_none())
    {
        source = super::super::scanner::index_discovered_session(
            db,
            &engine,
            &session_id,
            Some(workspace_path),
            |_| Ok(()),
        )?
        .or(source);
    }
    if let Some(path) = source
        .as_ref()
        .filter(|path| readable_transcript(&engine, path))
    {
        return Ok(SessionReference {
            engine,
            session_id,
            title,
            file_path: path.clone(),
            exported: false,
        });
    }

    let identity = format!("session\0{engine}\0{session_id}");
    let file_path = write_session_reference(app_home, &identity, |output| {
        writeln!(output, "{title}\nSession: {engine}/{session_id}")
            .map_err(|error| error.to_string())?;
        if write_reference_messages(db, &engine, &session_id, source.as_deref(), output)? {
            return Ok(());
        }
        if !live_messages.is_empty() {
            return write_live_reference(live_messages, output);
        }
        Err(format!(
            "conversation history not found: {engine}/{session_id}"
        ))
    })?;
    Ok(SessionReference {
        engine,
        session_id,
        title,
        file_path,
        exported: true,
    })
}

/// The frontend only supplies its buffered, visible conversation after the
/// native reader misses. Keep the most recent text within a fixed budget.
fn write_live_reference(
    messages: &[ReferenceMessage],
    mut output: impl Write,
) -> Result<(), String> {
    let mut remaining = 128 * 1024;
    let mut recent = Vec::new();
    for message in messages.iter().rev().take(40) {
        if !matches!(message.role.as_str(), "user" | "assistant") || message.text.trim().is_empty()
        {
            continue;
        }
        let text = &message.text;
        let mut start = text.len().saturating_sub(remaining.min(32 * 1024));
        while !text.is_char_boundary(start) {
            start += 1;
        }
        let text = &text[start..];
        remaining -= text.len();
        recent.push((&message.role, text));
        if remaining < 4 {
            break;
        }
    }
    if recent.is_empty() {
        return Err("conversation history is empty".into());
    }
    for (role, text) in recent.into_iter().rev() {
        writeln!(output, "\n[{role}]\n{text}").map_err(|error| error.to_string())?;
    }
    Ok(())
}

const MAX_REFERENCE_BYTES: usize = 512 * 1024;
const MAX_REFERENCE_FILES: usize = 128;
const REFERENCE_TTL: Duration = Duration::from_secs(14 * 24 * 3600);
const TRUNCATED: &str = "\n\n[Earlier export stopped at the session reference size limit.]\n";
static REFERENCE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

pub(crate) struct ReferenceWriter {
    output: BufWriter<fs::File>,
    remaining: usize,
    truncated: bool,
}

impl ReferenceWriter {
    fn message(&mut self, role: &str, text: &str) -> Result<(), String> {
        writeln!(self, "\n[{role}]\n{text}").map_err(|error| error.to_string())
    }

    fn finish(mut self) -> std::io::Result<()> {
        if self.truncated {
            self.output.write_all(TRUNCATED.as_bytes())?;
        }
        self.output.flush()
    }
}

impl Write for ReferenceWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.truncated {
            return Ok(bytes.len());
        }
        let mut take = bytes.len().min(self.remaining);
        if take < bytes.len() {
            self.truncated = true;
            // All export callers write UTF-8 strings. Drop any partial last character.
            while take > 0 && bytes[take] & 0xc0 == 0x80 {
                take -= 1;
            }
        }
        self.output.write_all(&bytes[..take])?;
        self.remaining -= take;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.output.flush()
    }
}

fn reference_dir(app_home: &Path, create: bool) -> Result<PathBuf, String> {
    let dir = app_home.join("session-refs");
    if create {
        fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    }
    let root = dunce::canonicalize(app_home).map_err(|error| error.to_string())?;
    let actual_dir = dunce::canonicalize(&dir).map_err(|error| error.to_string())?;
    if actual_dir != root.join("session-refs") {
        return Err(
            "session reference directory must be inside the application data directory".into(),
        );
    }
    Ok(dir)
}

fn managed_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn prune_refs(dir: &Path, now: SystemTime, newest: Option<&Path>) -> std::io::Result<()> {
    let mut exports = Vec::new();
    for entry in fs::read_dir(dir)?.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        if newest == Some(path.as_path()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let export = name.strip_suffix(".txt").is_some_and(managed_name);
        let temporary = name
            .strip_prefix('.')
            .and_then(|name| name.strip_suffix(".tmp"))
            .and_then(|name| name.split_once('-'))
            .is_some_and(|(hash, id)| managed_name(hash) && uuid::Uuid::parse_str(id).is_ok());
        if !export && !temporary {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if now
            .duration_since(modified)
            .is_ok_and(|age| age >= REFERENCE_TTL)
        {
            let _ = fs::remove_file(path);
        } else if export {
            exports.push((modified, path));
        }
    }
    exports.sort_unstable_by(|left, right| right.cmp(left));
    for (_, path) in exports
        .into_iter()
        .skip(MAX_REFERENCE_FILES - usize::from(newest.is_some()))
    {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

pub(crate) fn prune_session_references(app_home: &Path) {
    let _serial = REFERENCE_LOCK.lock();
    if let Ok(dir) = reference_dir(app_home, false) {
        let _ = prune_refs(&dir, SystemTime::now(), None);
    }
}

pub(crate) fn write_session_reference(
    app_home: &Path,
    identity: &str,
    write: impl FnOnce(&mut ReferenceWriter) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let _serial = REFERENCE_LOCK.lock();
    let dir = reference_dir(app_home, true)?;
    let identity = super::super::internal_frame_hash(identity);
    let file_path = dir.join(format!("{identity}.txt"));
    let temporary = dir.join(format!(".{identity}-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options
            .open(&temporary)
            .map_err(|error| error.to_string())?;
        let mut output = ReferenceWriter {
            output: BufWriter::new(file),
            remaining: MAX_REFERENCE_BYTES - TRUNCATED.len(),
            truncated: false,
        };
        write(&mut output)?;
        output.finish().map_err(|error| error.to_string())?;
        fs::rename(&temporary, &file_path).map_err(|error| error.to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result?;
    let _ = prune_refs(&dir, SystemTime::now(), Some(&file_path));
    Ok(file_path)
}

#[tauri::command]
pub async fn resolve_session_reference(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    workspace_path: String,
    title: Option<String>,
    live_messages: Option<Vec<ReferenceMessage>>,
) -> Result<SessionReference, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        resolve_session_reference_blocking(
            &db,
            &crate::paths::app_home(),
            engine,
            session_id,
            &workspace_path,
            title,
            live_messages.as_deref().unwrap_or_default(),
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_enforces_byte_cap_and_preserves_utf8() {
        let home = std::env::temp_dir().join(format!("ccgui-refs-cap-{}", uuid::Uuid::new_v4()));
        let path = write_session_reference(&home, "large", |out| {
            out.message("assistant", &"中文🙂".repeat(MAX_REFERENCE_BYTES))
        })
        .unwrap();
        let body = fs::read_to_string(path).unwrap();
        assert!(body.len() <= MAX_REFERENCE_BYTES);
        assert!(body.ends_with(TRUNCATED));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn expired_exports_and_stale_temp_files_are_pruned_and_count_is_bounded() {
        let home = std::env::temp_dir().join(format!("ccgui-refs-age-{}", uuid::Uuid::new_v4()));
        let path = write_session_reference(&home, "old", |out| out.message("user", "old")).unwrap();
        let dir = path.parent().unwrap();
        let expired = SystemTime::now() - REFERENCE_TTL - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(expired)
            .unwrap();
        let tmp = dir.join(format!(".{}-{}.tmp", "a".repeat(64), uuid::Uuid::new_v4()));
        fs::File::create(&tmp)
            .unwrap()
            .set_modified(expired)
            .unwrap();
        let unrelated = dir.join("notes.txt");
        fs::write(&unrelated, "do not touch").unwrap();
        for n in 0..MAX_REFERENCE_FILES {
            fs::write(dir.join(format!("{n:064x}.txt")), "recent").unwrap();
        }
        let newest =
            write_session_reference(&home, "new", |out| out.message("user", "new")).unwrap();
        assert!(!path.exists() && !tmp.exists());
        assert!(newest.exists() && unrelated.exists());
        assert_eq!(fs::read_dir(dir).unwrap().count(), MAX_REFERENCE_FILES + 1);
        let _ = fs::remove_dir_all(home);
    }
}
