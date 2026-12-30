use super::*;
use crate::history::edit;

struct NativeFile {
    bytes: Vec<u8>,
}

pub(super) struct TreeSnapshot {
    pub(super) view: Value,
    storage: PathBuf,
    metadata: PathBuf,
    files: BTreeMap<PathBuf, NativeFile>,
}

/// Reject symlinks/junction escapes anywhere below the indexed storage root,
/// including directories which do not yet exist in an empty native session.
pub(in crate::history) fn checked_path(
    root: &Path,
    path: &Path,
    file: bool,
) -> Result<bool, String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "OpenCode path escapes native storage")?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err("OpenCode native path contains an unsafe component".into());
        }
        current.push(component.as_os_str());
        let meta = match std::fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("Inspect OpenCode {}: {e}", current.display())),
        };
        if crate::paths::is_link_or_reparse_point(&meta)
            || !std::fs::canonicalize(&current)
                .map_err(|e| e.to_string())?
                .starts_with(root)
            || (current != path && !meta.is_dir())
        {
            return Err("OpenCode native path crosses a link or invalid directory".into());
        }
        if current == path && (file && !meta.is_file() || !file && !meta.is_dir()) {
            return Err("OpenCode native path has an unexpected file type".into());
        }
    }
    Ok(true)
}

fn tree_file(
    root: &Path,
    path: &Path,
    budget: &mut Budget,
    files: &mut BTreeMap<PathBuf, NativeFile>,
) -> Result<Value, String> {
    if !checked_path(root, path, true)? {
        return Err(format!(
            "OpenCode native file is missing: {}",
            path.display()
        ));
    }
    let mut bytes = Vec::new();
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() > (MAX_BYTES - budget.0) as u64 {
        return Err("OpenCode native session exceeds 64 MiB".into());
    }
    file.take((MAX_BYTES - budget.0 + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    budget.consume(bytes.len())?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Invalid OpenCode native JSON {}: {e}", path.display()))?;
    object(&value, "native record")?;
    files.insert(path.to_path_buf(), NativeFile { bytes });
    Ok(value)
}

fn source_matches(path: &Path, expected: &[u8]) -> Result<bool, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() != expected.len() as u64 {
        return Ok(false);
    }
    let mut buffer = [0u8; 8192];
    let mut offset = 0;
    loop {
        let count = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            return Ok(offset == expected.len());
        }
        let Some(bytes) = expected.get(offset..offset + count) else {
            return Ok(false);
        };
        if bytes != &buffer[..count] {
            return Ok(false);
        }
        offset += count;
    }
}

fn json_paths(root: &Path, dir: &Path) -> Result<Vec<PathBuf>, String> {
    if !checked_path(root, dir, false)? {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().and_then(|s| s.to_str()) == Some("json") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

fn check_tree_record(
    value: &Value,
    path: &Path,
    session_id: &str,
    message_id: Option<&str>,
) -> Result<(), String> {
    if Some(identity(value, "id")?) != path.file_stem().and_then(|s| s.to_str())
        || value.get("sessionID").and_then(Value::as_str) != Some(session_id)
        || message_id.is_some_and(|id| value.get("messageID").and_then(Value::as_str) != Some(id))
    {
        return Err("OpenCode native record does not match its filename/session ownership".into());
    }
    Ok(())
}

pub(super) fn tree_snapshot(path: &Path, session_id: &str) -> Result<TreeSnapshot, String> {
    let project = path.parent().ok_or("Invalid OpenCode session path")?;
    let session_dir = project.parent().ok_or("Invalid OpenCode session path")?;
    let project_name = project
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| safe_id(s))
        .ok_or("Invalid OpenCode project directory")?;
    if session_dir.file_name().and_then(|s| s.to_str()) != Some("session")
        || path.extension().and_then(|s| s.to_str()) != Some("json")
        || path.file_stem().and_then(|s| s.to_str()) != Some(session_id)
    {
        return Err("OpenCode session path does not match the native storage layout".into());
    }
    let storage = std::fs::canonicalize(
        session_dir
            .parent()
            .ok_or("Invalid OpenCode storage root")?,
    )
    .map_err(|e| format!("OpenCode storage root is unavailable: {e}"))?;
    let metadata = storage
        .join("session")
        .join(project_name)
        .join(format!("{session_id}.json"));
    let mut files = BTreeMap::new();
    let mut budget = Budget(0);
    let session = tree_file(&storage, &metadata, &mut budget, &mut files)?;
    if identity(&session, "id")? != session_id
        || session
            .get("projectID")
            .is_some_and(|id| id.as_str() != Some(project_name))
    {
        return Err("OpenCode native session metadata has mismatched ownership".into());
    }
    let mut messages = Vec::new();
    for message_path in json_paths(&storage, &storage.join("message").join(session_id))? {
        let message = tree_file(&storage, &message_path, &mut budget, &mut files)?;
        check_tree_record(&message, &message_path, session_id, None)?;
        let message_id = identity(&message, "id")?;
        let mut parts = Vec::new();
        for part_path in json_paths(&storage, &storage.join("part").join(message_id))? {
            let part = tree_file(&storage, &part_path, &mut budget, &mut files)?;
            check_tree_record(&part, &part_path, session_id, Some(message_id))?;
            parts.push(part);
        }
        messages.push(json!({"message":message,"parts":parts}));
    }
    let mut view = json!({"format":"opencode-tree","sessionId":session_id,"session":session,"messages":messages});
    canonicalize_view(&mut view);
    Ok(TreeSnapshot {
        view,
        storage,
        metadata,
        files,
    })
}

struct FileChange {
    path: PathBuf,
    original: Vec<u8>,
    replacement: Option<Vec<u8>>,
    backup: Option<PathBuf>,
}

fn plan_changes(
    snapshot: &mut TreeSnapshot,
    session_id: &str,
    edited: &Value,
) -> Result<Vec<FileChange>, String> {
    check_view(edited, "opencode-tree", session_id)?;
    same_fields(
        &snapshot.view["session"],
        &edited["session"],
        &["id", "projectID", "directory", "parentID"],
    )?;
    let original_messages = index_records(array(&snapshot.view["messages"], "messages")?, true)?;
    let edited_messages = index_records(array(&edited["messages"], "messages")?, true)?;
    let mut replacements = BTreeMap::new();
    replacements.insert(snapshot.metadata.clone(), &edited["session"]);
    for (id, entry) in edited_messages {
        let original = original_messages
            .get(id)
            .ok_or("Cannot insert or rename OpenCode messages")?;
        same_fields(
            &original["message"],
            &entry["message"],
            &["id", "sessionID", "messageID"],
        )?;
        replacements.insert(
            snapshot
                .storage
                .join("message")
                .join(session_id)
                .join(format!("{id}.json")),
            &entry["message"],
        );
        let original_parts = index_records(array(&original["parts"], "parts")?, false)?;
        for (part_id, part) in index_records(array(&entry["parts"], "parts")?, false)? {
            let original_part = original_parts
                .get(part_id)
                .ok_or("Cannot insert, rename or reparent OpenCode parts")?;
            same_fields(original_part, part, &["id", "sessionID", "messageID"])?;
            replacements.insert(
                snapshot
                    .storage
                    .join("part")
                    .join(id)
                    .join(format!("{part_id}.json")),
                part,
            );
        }
    }
    let mut originals = BTreeMap::new();
    originals.insert(snapshot.metadata.clone(), &snapshot.view["session"]);
    for entry in array(&snapshot.view["messages"], "messages")? {
        let id = identity(&entry["message"], "id")?;
        originals.insert(
            snapshot
                .storage
                .join("message")
                .join(session_id)
                .join(format!("{id}.json")),
            &entry["message"],
        );
        for part in array(&entry["parts"], "parts")? {
            let part_id = identity(part, "id")?;
            originals.insert(
                snapshot
                    .storage
                    .join("part")
                    .join(id)
                    .join(format!("{part_id}.json")),
                part,
            );
        }
    }
    let mut changes = Vec::new();
    let mut budget = Budget(0);
    for (path, native) in std::mem::take(&mut snapshot.files) {
        let replacement = replacements.get(&path).copied();
        if replacement == originals.get(&path).copied() {
            budget.consume(native.bytes.len())?;
            continue;
        }
        let replacement = replacement.map(|value| encode(value, true)).transpose()?;
        if let Some(bytes) = &replacement {
            budget.consume(bytes.len())?;
        }
        changes.push(FileChange {
            path,
            original: native.bytes,
            replacement,
            backup: None,
        });
    }
    Ok(changes)
}

fn rollback_change(storage: &Path, change: &FileChange) -> Result<(), String> {
    // Another writer may have recreated a deleted part or replaced our edit
    // while a later file was being checked. Keep their bytes on conflict.
    if let Some(backup) = &change.backup {
        if !checked_path(storage, backup, true)? || !source_matches(backup, &change.original)? {
            return Err(edit::SESSION_EDIT_CONFLICT.into());
        }
        // Create the original name without overwriting a concurrent file.
        // Keep the staged copy if the filesystem cannot restore it safely.
        std::fs::hard_link(backup, &change.path)
            .map_err(|e| format!("Restore staged part: {e}"))?;
        return std::fs::remove_file(backup).map_err(|e| format!("Remove staged link: {e}"));
    }
    let replacement = change
        .replacement
        .as_deref()
        .ok_or(edit::SESSION_EDIT_CONFLICT)?;
    if !checked_path(storage, &change.path, true)? || !source_matches(&change.path, replacement)? {
        return Err(edit::SESSION_EDIT_CONFLICT.into());
    }
    edit::atomic_write_existing(&change.path, &change.original)
}

fn apply_changes(storage: &Path, mut changes: Vec<FileChange>) -> Result<(), String> {
    let mut applied = 0;
    let result = (|| {
        for change in &mut changes {
            if !checked_path(storage, &change.path, true)?
                || !source_matches(&change.path, &change.original)?
            {
                return Err(edit::SESSION_EDIT_CONFLICT.into());
            }
            if let Some(bytes) = &change.replacement {
                edit::atomic_write_existing(&change.path, bytes)?;
            } else {
                let backup = change
                    .path
                    .with_file_name(format!(".ccgui-opencode-delete-{}", uuid::Uuid::new_v4()));
                std::fs::rename(&change.path, &backup)
                    .map_err(|e| format!("Stage OpenCode deletion: {e}"))?;
                change.backup = Some(backup);
            }
            applied += 1;
        }
        Ok::<(), String>(())
    })();
    if let Err(error) = result {
        let mut rollback_errors = Vec::new();
        for change in changes[..applied].iter().rev() {
            let rollback = rollback_change(storage, change);
            if let Err(error) = rollback {
                rollback_errors.push(error);
            }
        }
        return Err(if rollback_errors.is_empty() {
            error
        } else {
            format!(
                "{error}; OpenCode rollback failed: {}",
                rollback_errors.join("; ")
            )
        });
    }
    for change in changes {
        if let Some(backup) = change.backup {
            let _ = std::fs::remove_file(backup);
        }
    }
    Ok(())
}

pub(super) fn write_tree(
    path: &Path,
    session_id: &str,
    edited: &Value,
    expected_version: &str,
) -> Result<(String, String), String> {
    let mut snapshot = tree_snapshot(path, session_id)?;
    let (previous, version) = versioned_document(&snapshot.view)?;
    edit::check_version(expected_version, &version)?;
    let changes = plan_changes(&mut snapshot, session_id, edited)?;
    // Validate the complete return document before any native file changes.
    let canonical = versioned_document(edited)?;
    // Validate every native source before the first mutation. Do not delete a
    // directory: unrelated/unknown files alongside native JSON remain intact.
    for change in &changes {
        if !checked_path(&snapshot.storage, &change.path, true)?
            || !source_matches(&change.path, &change.original)?
        {
            return Err(edit::SESSION_EDIT_CONFLICT.into());
        }
    }
    // Recheck membership as well as bytes: a newly added message/part must not
    // disappear from the returned view just because it was absent above.
    let (_, current_version) = versioned_document(&tree_snapshot(path, session_id)?.view)?;
    edit::check_version(expected_version, &current_version)?;
    if !changes.is_empty() {
        // Every backup inside `storage/` is hidden: OpenCode ≤1.1 would read a
        // visible one as a missing record and fail its whole listing.
        for change in &changes {
            edit::preserve_backup(&change.path, &change.original, edit::BackupName::Hidden)?;
        }
        edit::preserve_private_backup(
            &snapshot.metadata.with_extension("ccgui-session.json"),
            previous.as_bytes(),
            edit::BackupName::Hidden,
        )?;
    }
    apply_changes(&snapshot.storage, changes)?;
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::fixtures::Scratch;

    #[test]
    fn late_conflict_reverts_both_replacement_and_staged_deletion() {
        let scratch = Scratch::new();
        let root = &scratch.0;
        let change = |name: &str, replacement: Option<Vec<u8>>| FileChange {
            path: root.join(name),
            original: b"before\n".to_vec(),
            replacement,
            backup: None,
        };
        std::fs::write(root.join("edited.json"), b"before\n").unwrap();
        std::fs::write(root.join("deleted.json"), b"before\n").unwrap();
        std::fs::write(root.join("stale.json"), b"other writer\n").unwrap();
        let changes = vec![
            change("edited.json", Some(b"after\n".to_vec())),
            change("deleted.json", None),
            change("stale.json", None),
        ];
        let conflict = apply_changes(root, changes).unwrap_err();
        assert_eq!(conflict, edit::SESSION_EDIT_CONFLICT);
        assert_eq!(
            std::fs::read(root.join("edited.json")).unwrap(),
            b"before\n"
        );
        assert_eq!(
            std::fs::read(root.join("deleted.json")).unwrap(),
            b"before\n"
        );
        assert_eq!(
            std::fs::read(root.join("stale.json")).unwrap(),
            b"other writer\n"
        );
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 3);
    }

    #[test]
    fn rollback_never_replaces_a_recreated_or_modified_file() {
        let scratch = Scratch::new();
        let root = &scratch.0;
        let path = root.join("part.json");
        let backup = root.join(".backup");
        std::fs::write(&backup, b"before").unwrap();
        std::fs::write(&path, b"another writer").unwrap();
        let mut change = FileChange {
            path: path.clone(),
            original: b"before".to_vec(),
            replacement: Some(b"ours".to_vec()),
            backup: None,
        };
        assert!(rollback_change(root, &change).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"another writer");
        change.replacement = None;
        change.backup = Some(backup.clone());
        assert!(rollback_change(root, &change).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"another writer");
        assert_eq!(std::fs::read(&backup).unwrap(), b"before");
    }
}
