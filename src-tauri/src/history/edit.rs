//! Identity-bound editing of complete native CLI session sources.

mod identity;
mod opencode;
pub(super) use opencode::{checked_path as checked_opencode_path, safe_id as safe_opencode_id};
mod replacement;
#[cfg(windows)]
pub(crate) use permissions::preserve_backup_windows_dacl;
#[cfg(target_os = "macos")]
pub(crate) use permissions::{macos_acl_snapshot_fd, macos_acl_snapshot_path};
pub(crate) use permissions::{preserve_source_permissions, replace_existing, secure_private_file};
pub(crate) use replacement::*;
mod permissions;
mod storage;
pub(in crate::history) use permissions::*;
pub(crate) use storage::stage_existing;
pub(in crate::history) use storage::*;

use base64::Engine as _;
use identity::{validate_native_content, validate_native_edit};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) const MAX_SESSION_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const SESSION_EDIT_CONFLICT: &str = "SESSION_EDIT_CONFLICT";

pub(super) fn document_version(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn check_version(expected: &str, actual: &str) -> Result<(), String> {
    if expected.is_empty() || expected != actual {
        return Err(SESSION_EDIT_CONFLICT.into());
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFileDocument {
    pub path: String,
    pub name: String,
    pub text: String,
    pub version: String,
}

pub(super) fn validate_session_id(session_id: &str) -> Result<(), String> {
    if session_id.is_empty()
        || session_id.trim() != session_id
        || matches!(session_id, "." | "..")
        || session_id
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
    {
        return Err("invalid native session id".into());
    }
    Ok(())
}

fn validate_engine(engine: &str) -> Result<(), String> {
    match engine {
        "claude" | "codex" | "pi" | "omp" | "qoder" | "qoder-cn" | "kimi" | "grok" | "minimax"
        | "dsh" | "opencode" => Ok(()),
        _ => Err(format!("unsupported native session engine: {engine}")),
    }
}

fn check_document_size(size: u64) -> Result<(), String> {
    if size > MAX_SESSION_DOCUMENT_BYTES {
        return Err("native session document exceeds the complete-document limit (64 MiB); no editable prefix was returned".into());
    }
    Ok(())
}

fn bounded_utf8(bytes: Vec<u8>) -> Result<String, String> {
    check_document_size(bytes.len() as u64)?;
    String::from_utf8(bytes).map_err(|e| format!("native session is not valid UTF-8: {e}"))
}

fn regular_source(path: &Path) -> Result<Metadata, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|e| format!("native source {} is unavailable: {e}", path.display()))?;
    if !metadata.file_type().is_file() {
        return Err(format!(
            "native source must be an existing regular file, not a symlink: {}",
            path.display()
        ));
    }
    // Do not let a replaced ancestor redirect the registered source elsewhere.
    for ancestor in path
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
    {
        let metadata = std::fs::symlink_metadata(ancestor).map_err(|e| {
            format!(
                "native source directory {} is unavailable: {e}",
                ancestor.display()
            )
        })?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "native source directory is a symlink: {}",
                ancestor.display()
            ));
        }
    }
    Ok(metadata)
}

fn physical_source(engine: &str, session_id: &str, path: &Path) -> Result<PathBuf, String> {
    if engine == "opencode" {
        if let Some((physical, stored_id)) = super::split_opencode_db_path(path) {
            if stored_id != session_id {
                return Err("OpenCode source address belongs to a different session".into());
            }
            return Ok(physical);
        }
    }
    Ok(path.to_path_buf())
}

fn validate_source_shape(engine: &str, session_id: &str, path: &Path) -> Result<(), String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "native source has no valid filename".to_string())?;
    let valid = match engine {
        "claude" | "qoder" | "qoder-cn" => name == format!("{session_id}.jsonl"),
        "dsh" => super::discovery::dsh_log_generation(name).is_some(),
        "grok" => {
            name == "chat_history.jsonl"
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str())
                    == Some(session_id)
        }
        "kimi" => name == "wire.jsonl",
        "minimax" => name == "messages.jsonl",
        "opencode" => {
            super::split_opencode_db_path(path).is_some() || name == format!("{session_id}.json")
        }
        // Timestamped OMP and Codex filenames are legitimate: their metadata
        // rows, not a guessed UUID-only filename, carry the session identity.
        "codex" | "pi" | "omp" => {
            path.extension().and_then(|extension| extension.to_str()) == Some("jsonl")
        }
        _ => false,
    };
    if !valid {
        return Err(format!(
            "native source path does not match {engine}/{session_id}"
        ));
    }
    if engine == "kimi" {
        validate_kimi_path(path)?;
    }
    Ok(())
}

fn validate_kimi_path(path: &Path) -> Result<(), String> {
    if path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        != Some("main")
        || path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            != Some("agents")
    {
        return Err("Kimi native transcript must be agents/main/wire.jsonl".into());
    }
    Ok(())
}

fn source_name(engine: &str, path: &Path, session_id: &str) -> Result<String, String> {
    let native = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "native source has no valid filename".to_string())?;
    match engine {
        "opencode" => Ok(format!("{session_id}.json")),
        "dsh" => native
            .strip_suffix(".zstd")
            .map(str::to_string)
            .ok_or_else(|| "DSH source is not a native .jsonl.zstd transcript".to_string()),
        _ => Ok(native.to_string()),
    }
}

fn read_native_bytes(path: &Path) -> Result<(Vec<u8>, Metadata), String> {
    let metadata = regular_source(path)?;
    check_document_size(metadata.len())?;
    let file =
        File::open(path).map_err(|e| format!("read native source {}: {e}", path.display()))?;
    if !same_source(&metadata, &file.metadata().map_err(|e| e.to_string())?) {
        return Err(format!(
            "{SESSION_EDIT_CONFLICT}: native source changed during read"
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_SESSION_DOCUMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read native source {}: {e}", path.display()))?;
    check_document_size(bytes.len() as u64)?;
    if !same_source(&metadata, &regular_source(path)?) {
        return Err(format!(
            "{SESSION_EDIT_CONFLICT}: native source changed during read"
        ));
    }
    Ok((bytes, metadata))
}

fn decode_native_text<'a>(engine: &str, bytes: &'a [u8]) -> Result<Cow<'a, str>, String> {
    if engine == "dsh" {
        let decoder = zstd::stream::read::Decoder::new(bytes)
            .map_err(|e| format!("decode native DSH source: {e}"))?;
        let mut decoded = Vec::new();
        decoder
            .take(MAX_SESSION_DOCUMENT_BYTES + 1)
            .read_to_end(&mut decoded)
            .map_err(|e| format!("decode native DSH source: {e}"))?;
        bounded_utf8(decoded).map(Cow::Owned)
    } else {
        std::str::from_utf8(bytes)
            .map(Cow::Borrowed)
            .map_err(|e| format!("native session is not valid UTF-8: {e}"))
    }
}

#[cfg(test)]
fn read_native_text(engine: &str, path: &Path) -> Result<String, String> {
    let (bytes, _) = read_native_bytes(path)?;
    if engine == "dsh" {
        decode_native_text(engine, &bytes).map(Cow::into_owned)
    } else {
        bounded_utf8(bytes)
    }
}

fn read_local(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
) -> Result<SessionFileDocument, String> {
    validate_engine(engine)?;
    validate_session_id(session_id)?;
    let source = super::reader::session_file_path(db, engine, session_id)?;
    validate_source_shape(engine, session_id, &source)?;
    let physical = physical_source(engine, session_id, &source)?;
    regular_source(&physical)?;
    let _guard = (engine == "codex")
        .then(|| super::codex_image_budget::read_guard(&source))
        .transpose()?;
    let (text, version) = match engine {
        "opencode" => opencode::read(&source, session_id)?,
        _ => {
            let (bytes, _) = read_native_bytes(&source)?;
            let version = document_version(&bytes);
            let text = if engine == "dsh" {
                decode_native_text(engine, &bytes)?.into_owned()
            } else {
                bounded_utf8(bytes)?
            };
            validate_native_content(engine, session_id, &text)?;
            (text, version)
        }
    };
    check_document_size(text.len() as u64)?;
    Ok(SessionFileDocument {
        name: source_name(engine, &physical, session_id)?,
        path: physical.to_string_lossy().into_owned(),
        text,
        version,
    })
}

#[cfg(test)]
fn write_local(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    content: &str,
) -> Result<(), String> {
    validate_engine(engine)?;
    validate_session_id(session_id)?;
    check_document_size(content.len() as u64)?;
    let source = local_source(db, engine, session_id)?;
    let version = read_local(db, engine, session_id)?.version;
    write_local_source(engine, session_id, &source, content.to_owned(), &version).map(|_| ())
}

fn local_source(db: &crate::db::Db, engine: &str, session_id: &str) -> Result<PathBuf, String> {
    let source = super::reader::session_file_path(db, engine, session_id)?;
    validate_source_shape(engine, session_id, &source)?;
    Ok(source)
}

fn write_local_document(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    content: String,
    expected_version: &str,
) -> Result<SessionFileDocument, String> {
    let source = local_source(db, engine, session_id)?;
    let physical = physical_source(engine, session_id, &source)?;
    let name = source_name(engine, &physical, session_id)?;
    let _guard = (engine == "codex")
        .then(|| super::codex_image_budget::read_guard(&source))
        .transpose()?;
    let result = write_local_source(engine, session_id, &source, content, expected_version);
    // Even a failed save may have changed files (an OpenCode rollback can fail).
    super::reader::forget_parsed_session(&source);
    if let Err(error) = mark_session_for_reindex(db, engine, session_id) {
        // The source is already written; never report a committed save as failed.
        eprintln!("[history] re-index {engine}/{session_id} after native save: {error}");
    }
    let (text, version) = result?;
    Ok(SessionFileDocument {
        path: physical.to_string_lossy().into_owned(),
        name,
        text,
        version,
    })
}

/// The save need not move the stat this session's index row (title, preview,
/// search) is keyed on: an OpenCode part edit, a SQLite WAL write. Make the
/// next scan re-summarize it instead of reusing the row.
fn mark_session_for_reindex(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
) -> Result<(), String> {
    let conn = db.0.lock();
    conn.execute(
        "UPDATE sessions SET file_mtime_ms=-1 WHERE engine=?1 AND session_id=?2",
        rusqlite::params![engine, session_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM meta WHERE key='stat_signature'", [])
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn write_local_source(
    engine: &str,
    session_id: &str,
    source: &Path,
    content: String,
    expected_version: &str,
) -> Result<(String, String), String> {
    validate_engine(engine)?;
    check_version(expected_version, expected_version)?;
    let physical = physical_source(engine, session_id, source)?;
    let metadata = regular_source(&physical)?;
    if metadata.permissions().readonly() {
        return Err(format!(
            "native source is read-only: {}",
            physical.display()
        ));
    }
    match engine {
        "opencode" => opencode::write(source, session_id, &content, expected_version),
        _ => {
            let (original_bytes, metadata) = read_native_bytes(source)?;
            check_version(expected_version, &document_version(&original_bytes))?;
            let original = decode_native_text(engine, &original_bytes)?;
            validate_native_edit(engine, session_id, &original, &content)?;
            let compressed;
            let bytes = if engine == "dsh" {
                compressed = zstd::stream::encode_all(content.as_bytes(), 3)
                    .map_err(|e| format!("compress native DSH transcript: {e}"))?;
                compressed.as_slice()
            } else {
                content.as_bytes()
            };
            let version = document_version(bytes);
            atomic_write_existing_checked(source, bytes, &metadata, Some(&original_bytes))?;
            Ok((content, version))
        }
    }
}

fn validate_remote_path(engine: &str, session_id: &str, path: &str) -> Result<(), String> {
    validate_engine(engine)?;
    validate_session_id(session_id)?;
    if matches!(engine, "agy" | "opencode") {
        return Err(format!(
            "remote native {engine} database editing is unsupported by the workspace transport"
        ));
    }
    if !super::reader::is_plausible_remote_session_path(engine, path) {
        return Err(format!("invalid remote native session path: {path}"));
    }
    validate_source_shape(engine, session_id, Path::new(path))?;
    Ok(())
}

fn remote_transport(
    db: &crate::db::Db,
    workspace: Option<&str>,
    engine: &str,
    session_id: &str,
    path: &str,
) -> Result<crate::engine::wsl_transport::WslTransport, String> {
    validate_remote_path(engine, session_id, path)?;
    let workspace = workspace
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            "remote native session editing requires its registered workspace".to_string()
        })?;
    crate::engine::wsl_transport::transport_for_workspace(db, workspace)
        .ok_or_else(|| format!("workspace {workspace} has no registered remote transport"))
}

// realpath -s normalizes dot/repeated separators without following symlinks;
// comparing it with realpath -e excludes ancestor symlinks as well as the leaf.
fn remote_source_guard(quoted: &str) -> String {
    format!("src={quoted}\n[ -f \"$src\" ] && [ ! -L \"$src\" ] && [ -r \"$src\" ] || {{ echo 'native source missing or unreadable' >&2; exit 3; }}\n\
        resolved=$(realpath -e -- \"$src\") && lexical=$(realpath -ms -- \"$src\") || exit 3\n\
        [ \"$resolved\" = \"$lexical\" ] || {{ echo 'native source symlink boundary rejected' >&2; exit 3; }}\n\
        sz=$(stat -c %s -- \"$src\") || exit 3\n\
        [ \"$sz\" -le {MAX_SESSION_DOCUMENT_BYTES} ] || {{ echo 'native source exceeds 64 MiB' >&2; exit 4; }}\n")
}

// Reads and successful saves use the same bounded, metadata-checked native
// snapshot. A CLI append before this snapshot is included; one during it fails.
fn remote_snapshot_script(quoted: &str) -> String {
    format!("{}\nsignature=$(stat -c '%d:%i:%s:%y:%z' -- \"$src\") || exit 3\n\
        printf '%s\\n' \"$signature\"\ndd if=\"$src\" bs=65536 count=1025 status=none | base64 -w0\n\
        [ \"$(stat -c '%d:%i:%s:%y:%z' -- \"$src\")\" = \"$signature\" ] || {{ echo '{SESSION_EDIT_CONFLICT}: native source changed during read; reload before saving again' >&2; exit 5; }}",
        remote_source_guard(quoted))
}

fn decode_remote_snapshot(
    engine: &str,
    session_id: &str,
    raw: &str,
) -> Result<(String, String), String> {
    let (signature, encoded) = raw
        .split_once('\n')
        .ok_or_else(|| "remote native source response is incomplete".to_string())?;
    let signature = signature.trim_end_matches('\r').to_string();
    check_version(&signature, &signature)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|e| format!("decode remote native source: {e}"))?;
    check_document_size(bytes.len() as u64)?;
    let text = if engine == "dsh" {
        let decoder = zstd::stream::read::Decoder::new(bytes.as_slice())
            .map_err(|e| format!("decode remote native DSH source: {e}"))?;
        let mut decoded = Vec::new();
        decoder
            .take(MAX_SESSION_DOCUMENT_BYTES + 1)
            .read_to_end(&mut decoded)
            .map_err(|e| format!("decode remote native DSH source: {e}"))?;
        bounded_utf8(decoded)?
    } else {
        bounded_utf8(bytes)?
    };
    validate_native_content(engine, session_id, &text)?;
    Ok((text, signature))
}

fn parse_remote_source(
    engine: &str,
    session_id: &str,
    path: &str,
    raw: &str,
) -> Result<SessionFileDocument, String> {
    let (text, signature) = decode_remote_snapshot(engine, session_id, raw)?;
    Ok(SessionFileDocument {
        name: source_name(engine, Path::new(path), session_id)?,
        path: path.to_owned(),
        text,
        version: signature,
    })
}

async fn read_remote_source(
    transport: &crate::engine::wsl_transport::WslTransport,
    engine: &str,
    session_id: &str,
    path: &str,
) -> Result<(String, String), String> {
    let quoted = crate::engine::wsl_transport::sh_quote(path);
    let script = format!(
        "set -e\nset -o pipefail\n{}",
        remote_snapshot_script(&quoted)
    );
    let raw = crate::engine::wsl_transport::run_script_output(transport, &script).await?;
    decode_remote_snapshot(engine, session_id, &raw)
}

fn remote_write_script(
    engine: &str,
    session_id: &str,
    path: &str,
    content: &str,
    signature: &str,
) -> Result<String, String> {
    validate_remote_path(engine, session_id, path)?;
    validate_native_content(engine, session_id, content)?;
    check_version(signature, signature)?;
    let bytes;
    let payload = if engine == "dsh" {
        bytes = zstd::stream::encode_all(content.as_bytes(), 3)
            .map_err(|e| format!("compress remote native DSH source: {e}"))?;
        bytes.as_slice()
    } else {
        content.as_bytes()
    };
    check_document_size(payload.len() as u64)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
    let quoted = crate::engine::wsl_transport::sh_quote(path);
    let signature = crate::engine::wsl_transport::sh_quote(signature);
    Ok(format!("set -e\nset -o pipefail\numask 077\n{}\n\
        expected={signature}\n[ \"$(stat -c '%d:%i:%s:%y:%z' -- \"$src\")\" = \"$expected\" ] || {{ echo '{SESSION_EDIT_CONFLICT}: native source changed before save' >&2; exit 5; }}\n\
        [ -w \"$src\" ] || {{ echo 'native source is read-only' >&2; exit 3; }}\n\
        dir=$(dirname -- \"$src\")\nbackup=\"$src.ccgui-backup\"\n\
        [ ! -L \"$backup\" ] && {{ [ ! -e \"$backup\" ] || {{ [ -f \"$backup\" ] && [ -w \"$backup\" ]; }}; }} || {{ echo 'unsafe native backup destination' >&2; exit 3; }}\n\
        tmp=$(mktemp -- \"$dir/.ccgui-session.XXXXXXXX\")\nbak=''\n\
        trap 'rm -f -- \"$tmp\"; [ -z \"$bak\" ] || rm -f -- \"$bak\"' EXIT\n\
        base64 -d > \"$tmp\" <<'CCGUI_SESSION_PAYLOAD'\n{encoded}\nCCGUI_SESSION_PAYLOAD\n\
        cp --attributes-only --preserve=mode,ownership -- \"$src\" \"$tmp\"\nsync -f -- \"$tmp\"\n\
        bak=$(mktemp -- \"$dir/.ccgui-backup.XXXXXXXX\")\n\
        cp --preserve=mode,ownership -- \"$src\" \"$bak\"\nsync -f -- \"$bak\"\n\
        [ -f \"$src\" ] && [ ! -L \"$src\" ] && [ \"$(stat -c '%d:%i:%s:%y:%z' -- \"$src\")\" = \"$expected\" ] || {{ echo '{SESSION_EDIT_CONFLICT}: native source changed during save' >&2; exit 5; }}\n\
        [ \"$(realpath -e -- \"$src\")\" = \"$lexical\" ] || {{ echo '{SESSION_EDIT_CONFLICT}: native source boundary changed during save' >&2; exit 5; }}\n\
        [ ! -L \"$backup\" ] && {{ [ ! -e \"$backup\" ] || {{ [ -f \"$backup\" ] && [ -w \"$backup\" ]; }}; }} || exit 3\n\
        mv -fT -- \"$bak\" \"$backup\"\nsync -f -- \"$dir\"\n\
        [ \"$(stat -c '%d:%i:%s:%y:%z' -- \"$src\")\" = \"$expected\" ] || {{ echo '{SESSION_EDIT_CONFLICT}: native source changed while backing up' >&2; exit 5; }}\n\
        mv -fT -- \"$tmp\" \"$src\"\ntrap - EXIT\n{}",
        remote_source_guard(&quoted), remote_snapshot_script(&quoted)))
}

#[tauri::command]
pub async fn read_session_file(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    workspace_path: Option<String>,
    remote_path: Option<String>,
) -> Result<SessionFileDocument, String> {
    if let Some(remote_path) = remote_path {
        let transport = remote_transport(
            &state.db,
            workspace_path.as_deref(),
            &engine,
            &session_id,
            &remote_path,
        )?;
        let (text, version) =
            read_remote_source(&transport, &engine, &session_id, &remote_path).await?;
        return Ok(SessionFileDocument {
            name: source_name(&engine, Path::new(&remote_path), &session_id)?,
            path: remote_path,
            text,
            version,
        });
    }
    if engine == "omp" {
        // Release the session from the resident OMP ACP daemon BEFORE reading
        // the transcript: `session/close` appends a `custom/session_exit` line,
        // so closing first keeps `expected_version` aligned and stops prewarm
        // from reloading the pre-edit tree while the editor is open.
        // Best-effort here so read-only viewing still works during an active
        // turn; saving is guarded strictly below.
        let _ = state.omp_daemon.release_session_for_edit(&session_id).await;
    }
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || read_local(&db, &engine, &session_id))
        .await
        .map_err(|e| e.to_string())?
}

fn external_text_source(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
) -> Result<PathBuf, String> {
    validate_engine(engine)?;
    validate_session_id(session_id)?;
    if matches!(engine, "dsh" | "opencode" | "agy") {
        return Err("native session uses compressed or database storage; use software supporting its format, not a text editor".into());
    }
    let source = local_source(db, engine, session_id)?;
    let _guard = (engine == "codex")
        .then(|| super::codex_image_budget::read_guard(&source))
        .transpose()?;
    regular_source(&source)?;
    Ok(source)
}

#[tauri::command]
pub async fn open_session_file_in_default_editor(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
) -> Result<(), String> {
    if engine == "omp" {
        state
            .omp_daemon
            .release_session_for_edit(&session_id)
            .await?;
    }
    let db = Arc::clone(&state.db);
    let processes = Arc::clone(&state.processes);
    tauri::async_runtime::spawn_blocking(move || {
        let _edit = processes.begin_session_edit(&session_id)?;
        // Resolve the current registered source again. Never launch a stale UI
        // path or read the oversized transcript into memory just to open it.
        let source = external_text_source(&db, &engine, &session_id)?;
        crate::open_app::open_in_default_text_editor(&source)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn write_session_file(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    content: String,
    expected_version: String,
    workspace_path: Option<String>,
    remote_path: Option<String>,
) -> Result<SessionFileDocument, String> {
    validate_engine(&engine)?;
    validate_session_id(&session_id)?;
    check_document_size(content.len() as u64)?;
    check_version(&expected_version, &expected_version)?;
    if let Some(remote_path) = remote_path {
        let transport = remote_transport(
            &state.db,
            workspace_path.as_deref(),
            &engine,
            &session_id,
            &remote_path,
        )?;
        let _edit = state.processes.begin_session_edit(&session_id)?;
        let (original, signature) =
            read_remote_source(&transport, &engine, &session_id, &remote_path).await?;
        check_version(&expected_version, &signature)?;
        validate_native_edit(&engine, &session_id, &original, &content)?;
        let script = remote_write_script(
            &engine,
            &session_id,
            &remote_path,
            &content,
            &expected_version,
        )?;
        let current = remote_transport(
            &state.db,
            workspace_path.as_deref(),
            &engine,
            &session_id,
            &remote_path,
        )?;
        if current.host != transport.host
            || current.port != transport.port
            || current.user != transport.user
            || current.distro != transport.distro
            || current.control_path != transport.control_path
            || current.workspace != transport.workspace
            || current.engine_paths != transport.engine_paths
        {
            return Err("workspace remote transport changed during native session save".into());
        }
        // The final expected-version check and rename still cannot exclude an
        // external CLI write between them. This snapshot fixes the separate
        // post-commit text/token race; it is not an external-writer lock.
        let raw = crate::engine::wsl_transport::run_script_output(&current, &script).await?;
        let document = parse_remote_source(&engine, &session_id, &remote_path, &raw)?;
        drop(_edit);
        return Ok(document);
    }
    if engine == "omp" {
        // Ensure no daemon still holds an in-memory copy of this session before
        // writing. Never call `session/close` here: OMP appends `session_exit`
        // pointing at its stale in-memory leaf, which would both break
        // `expected_version` and orphan the leaf if the edit trimmed the tail.
        state
            .omp_daemon
            .ensure_session_unloaded_for_write(&session_id)
            .await?;
    }
    let db = Arc::clone(&state.db);
    let processes = Arc::clone(&state.processes);
    let engine_for_write = engine.clone();
    let session_for_write = session_id.clone();
    let document = tauri::async_runtime::spawn_blocking(move || {
        let _edit = processes.begin_session_edit(&session_for_write)?;
        // The per-session lease excludes starts without holding the global
        // process registry mutex during file I/O or database transactions.
        let result = write_local_document(
            &db,
            &engine_for_write,
            &session_for_write,
            content,
            &expected_version,
        );
        drop(_edit);
        result
    })
    .await
    .map_err(|e| e.to_string())??;
    if engine == "omp" {
        state.omp_daemon.finish_session_edit(&session_id);
    }
    Ok(document)
}

#[cfg(test)]
mod tests;
