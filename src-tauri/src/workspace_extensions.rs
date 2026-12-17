//! Execution consent belongs to the desktop database. A full settings save,
//! including one from an older or remote client, cannot carry an approval.
use crate::db::{remote_workspace_meta, Db};
use rusqlite::{params, OptionalExtension};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// Canonical paths catch redirected links. The filesystem identity also catches
// a checkout replaced at exactly the same pathname.
#[cfg(unix)]
fn directory_id(path: &Path) -> std::io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.metadata()?;
    if !meta.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    let birth = meta.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    Ok(format!("{}:{}:{}", meta.dev(), meta.ino(), birth.map_or(0, |t| t.as_nanos())))
}

#[cfg(windows)]
fn directory_id(path: &Path) -> std::io::Result<String> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_FLAG_BACKUP_SEMANTICS,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the handle for the entire call, info is writable.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(std::io::Error::other)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    if info.nFileIndexHigh == 0 && info.nFileIndexLow == 0 {
        return Err(std::io::Error::other("directory has no stable file ID"));
    }
    Ok(format!("{}:{}:{}:{}:{}", info.dwVolumeSerialNumber, info.nFileIndexHigh,
        info.nFileIndexLow, info.ftCreationTime.dwHighDateTime, info.ftCreationTime.dwLowDateTime))
}

fn directory(path: &str) -> std::io::Result<(PathBuf, String)> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
        use std::path::Prefix;
        if let Prefix::UNC(host, _) | Prefix::VerbatimUNC(host, _) = prefix.kind() {
            if host.eq_ignore_ascii_case(std::ffi::OsStr::new("wsl$"))
                || host.eq_ignore_ascii_case(std::ffi::OsStr::new("wsl.localhost"))
            {
                return Err(std::io::Error::other("Pi workspace trust is unavailable for WSL"));
            }
        }
    }
    let root = dunce::canonicalize(path)?;
    let id = directory_id(&root)?;
    Ok((root, id))
}

pub(crate) fn trusted_pi_root(
    db: &Db, path: &str, workspace_id: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    let grant = db.read().query_row(
        "SELECT w.meta, t.root, t.directory_id FROM workspaces w
         JOIN pi_workspace_trust t ON t.workspace_id=w.id AND t.path=w.path
         WHERE w.path=?1 AND (?2 IS NULL OR w.id=?2)",
        params![path, workspace_id],
        |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
    ).optional().map_err(|e| e.to_string())?;
    let Some((meta, saved_root, saved_id)) = grant else { return Ok(None) };
    if remote_workspace_meta(meta.as_deref()) {
        return Ok(None);
    }
    match directory(path) {
        Ok((root, id)) if root.to_str() == Some(saved_root.as_str()) && id == saved_id => Ok(Some(root)),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Resolve an exact session ID or file to one indexed Pi transcript and pin
/// that file in argv. Letting the CLI do a second ID/prefix search could
/// choose a different project. Unknown sessions retain native trust behavior.
fn pi_resume_file(db: &Db, workspace: &str, selector: &str, root: &Path) -> Option<String> {
    let query = if Path::new(selector).is_absolute() {
        "SELECT session_id,file_path FROM sessions
         WHERE engine='pi' AND workspace_path=?1 AND file_path=?2"
    } else {
        "SELECT session_id,file_path FROM sessions
         WHERE engine='pi' AND workspace_path=?1 AND session_id=?2"
    };
    let (id, path): (String, String) = db.read().query_row(
        query, [workspace, selector], |row| Ok((row.get(0)?, row.get(1)?)),
    ).ok()?;
    let file = Path::new(&path);
    if !file.is_absolute() || !file.is_file() || id.is_empty() {
        return None;
    }
    let file = dunce::canonicalize(file).ok()?;
    if !crate::history::discovery::pi_resume_matches(&file, &id, root) {
        return None;
    }
    file.into_os_string().into_string().ok()
}

pub(crate) fn approve_pi_launch(db: &Db, req: &mut crate::engine::SendRequest) -> bool {
    let Some(path) = req.workspace.to_str() else { return false };
    let Ok(Some(root)) = trusted_pi_root(db, path, None) else { return false };
    if let Some(selector) = req.session_id.as_deref() {
        let Some(file) = pi_resume_file(db, path, selector, &root) else { return false };
        req.session_id = Some(file);
    }
    req.workspace = root;
    true
}

pub(crate) fn save_pi(db: &Db, id: &str, path: &str, trusted: bool) -> Result<bool, String> {
    if !trusted {
        // Revocation also works when the directory has disappeared.
        db.0.lock().execute(
            "DELETE FROM pi_workspace_trust WHERE workspace_id=?1 AND path=?2", [id, path],
        ).map_err(|e| e.to_string())?;
        return Ok(false);
    }
    let meta: Option<String> = db.read().query_row(
        "SELECT meta FROM workspaces WHERE id=?1 AND path=?2", [id, path], |row| row.get(0),
    ).map_err(|e| e.to_string())?;
    if remote_workspace_meta(meta.as_deref()) {
        return Err("Pi workspace trust is unavailable for WSL".into());
    }
    let (root, key) = directory(path).map_err(|e| e.to_string())?;
    let root = root.to_str().ok_or("workspace path is not UTF-8")?;
    // Recheck the registration in the same statement as the write, without
    // holding the DB lock across filesystem I/O.
    let changed = db.0.lock().execute(
        "INSERT INTO pi_workspace_trust(workspace_id,path,root,directory_id)
         SELECT id,path,?3,?4 FROM workspaces WHERE id=?1 AND path=?2 AND meta IS ?5
         ON CONFLICT(workspace_id) DO UPDATE SET path=excluded.path,
             root=excluded.root,directory_id=excluded.directory_id",
        params![id, path, root, key, meta],
    ).map_err(|e| e.to_string())?;
    if changed != 1 {
        return Err("workspace changed during approval".into());
    }
    Ok(true)
}

pub(crate) fn omp_enabled(db: &Db) -> Result<bool, String> {
    db.read().query_row(
        "SELECT EXISTS(SELECT 1 FROM meta WHERE key='omp_workspace_extensions' AND value='1')",
        [], |row| row.get(0),
    ).map_err(|e| e.to_string())
}

pub(crate) fn save_omp(db: &Db, enabled: bool) -> Result<bool, String> {
    db.0.lock().execute(
        "INSERT INTO meta(key,value) VALUES ('omp_workspace_extensions',?1)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value", [enabled],
    ).map_err(|e| e.to_string())?;
    Ok(enabled)
}

#[tauri::command]
pub async fn get_pi_workspace_trust(
    db: tauri::State<'_, Arc<Db>>, workspace_id: String, workspace_path: String,
) -> Result<bool, String> {
    let db = Arc::clone(&db);
    tauri::async_runtime::spawn_blocking(move || {
        trusted_pi_root(&db, &workspace_path, Some(&workspace_id)).map(|root| root.is_some())
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn set_pi_workspace_trust(
    db: tauri::State<'_, Arc<Db>>, workspace_id: String, workspace_path: String, trusted: bool,
) -> Result<bool, String> {
    let db = Arc::clone(&db);
    tauri::async_runtime::spawn_blocking(move || save_pi(&db, &workspace_id, &workspace_path, trusted))
        .await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_omp_workspace_extensions(db: tauri::State<'_, Arc<Db>>) -> Result<bool, String> {
    let db = Arc::clone(&db);
    tauri::async_runtime::spawn_blocking(move || omp_enabled(&db)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn set_omp_workspace_extensions(
    db: tauri::State<'_, Arc<Db>>, enabled: bool,
) -> Result<bool, String> {
    let db = Arc::clone(&db);
    tauri::async_runtime::spawn_blocking(move || save_omp(&db, enabled)).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::test_support::{create_dir_link, Scratch};

    fn register(db: &Db, id: &str, path: &str) {
        db.0.lock().execute(
            "INSERT INTO workspaces(id,path,name) VALUES (?1,?2,?1)", [id, path],
        ).unwrap();
    }

    #[test]
    fn grants_follow_neither_replaced_directories_nor_reused_registrations() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        let root = scratch.path("A");
        let path = root.to_str().unwrap();
        std::fs::create_dir(&root).unwrap();
        register(&db, "a", path);
        let trusted = || trusted_pi_root(&db, path, None).unwrap().is_some();
        assert!(save_pi(&db, "a", path, true).unwrap());
        assert!(trusted());
        std::fs::rename(&root, scratch.path("old")).unwrap();
        assert!(!trusted());
        std::fs::create_dir(&root).unwrap();
        assert!(!trusted());
        assert!(save_pi(&db, "a", path, true).unwrap());
        db.0.lock().execute("DELETE FROM workspaces WHERE id='a'", []).unwrap();
        register(&db, "a", path);
        assert!(!trusted());
        assert!(save_pi(&db, "wrong-id", path, true).is_err());
        assert!(save_pi(&db, "a", "different-path", true).is_err());
        assert!(!trusted());
    }

    #[test]
    fn changed_link_target_and_remote_workspaces_do_not_inherit_trust() {
        let scratch = Scratch::new();
        let db = Db::open_at(&scratch.path("app.db")).unwrap();
        let a = scratch.path("A");
        let b = scratch.path("B");
        let alias = scratch.path("alias");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        assert!(create_dir_link(&alias, &a));
        let path = alias.to_str().unwrap();
        register(&db, "alias", path);
        assert!(save_pi(&db, "alias", path, true).unwrap());
        assert!(trusted_pi_root(&db, a.to_str().unwrap(), None).unwrap().is_none());
        std::fs::rename(&alias, scratch.path("old-link")).unwrap();
        assert!(create_dir_link(&alias, &b));
        assert!(trusted_pi_root(&db, path, None).unwrap().is_none());
        db.0.lock().execute("UPDATE workspaces SET meta=?1", [r#"{"wsl":{}}"#]).unwrap();
        assert!(save_pi(&db, "alias", path, true).is_err());
        assert!(trusted_pi_root(&db, path, None).unwrap().is_none());
        assert!(!save_pi(&db, "alias", path, false).unwrap());
    }

    #[test]
    fn concurrent_worktrees_keep_independent_decisions_across_restart() {
        let scratch = Scratch::new();
        let db_path = scratch.path("app.db");
        let db = Db::open_at(&db_path).unwrap();
        let a = scratch.path("A");
        let b = scratch.path("B");
        let a = a.to_str().unwrap();
        let b = b.to_str().unwrap();
        for (id, path) in [("a", a), ("b", b)] {
            std::fs::create_dir(path).unwrap();
            register(&db, id, path);
        }
        db.0.lock().execute(
            "UPDATE workspaces SET kind='worktree',parent_id='a' WHERE id='b'", [],
        ).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| assert!(save_pi(&db, "a", a, true).unwrap()));
            scope.spawn(|| assert!(save_pi(&db, "b", b, true).unwrap()));
        });
        assert!(trusted_pi_root(&db, a, None).unwrap().is_some());
        assert!(trusted_pi_root(&db, b, None).unwrap().is_some());
        assert!(!save_pi(&db, "a", a, false).unwrap());
        drop(db);
        let db = Db::open_at(&db_path).unwrap();
        assert!(trusted_pi_root(&db, a, None).unwrap().is_none());
        assert!(trusted_pi_root(&db, b, None).unwrap().is_some());
    }
}
