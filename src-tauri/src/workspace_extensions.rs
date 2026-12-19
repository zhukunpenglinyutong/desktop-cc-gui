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

pub(crate) fn wsl_share(path: &str) -> bool {
    if !path.starts_with(['/', '\\']) {
        return false;
    }
    let normalized = path.replace('\\', "/");
    let Some(unc) = normalized.strip_prefix("//") else { return false };
    let mut parts = unc.split('/');
    let host = match parts.next() {
        Some("?") if parts.next().is_some_and(|p| p.eq_ignore_ascii_case("UNC")) => parts.next(),
        host => host,
    };
    host.is_some_and(|h| h.eq_ignore_ascii_case("wsl$") || h.eq_ignore_ascii_case("wsl.localhost"))
}

/// A remote registration can have incomplete connection details. Failure to
/// construct an SSH transport must not turn that path into a local mount.
pub(crate) fn remote_registration(db: &Db, path: &str) -> Result<bool, String> {
    let meta = db.read().query_row(
        "SELECT meta FROM workspaces WHERE path=?1", [path], |r| r.get::<_, Option<String>>(0),
    ).optional().map_err(|e| e.to_string())?.flatten();
    Ok(remote_workspace_meta(meta.as_deref()))
}

fn directory(path: &str) -> std::io::Result<(PathBuf, String)> {
    if wsl_share(path) || !Path::new(path).is_absolute() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let root = dunce::canonicalize(path)?;
    if root.to_str().is_some_and(wsl_share) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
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

/// Pi records the canonical cwd, even if the only registered path is a link.
/// Only map exact, currently trusted targets. Prefer an explicit registration
/// of the real path, then the first registered alias in stable path order.
pub(crate) fn pi_aliases(db: &Db) -> Result<std::collections::BTreeMap<String, String>, String> {
    let paths = {
        let conn = db.read();
        let mut stmt = conn.prepare(
            "SELECT path FROM pi_workspace_trust WHERE path <> root ORDER BY path"
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0)).map_err(|e| e.to_string())?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?
    };
    let mut aliases = std::collections::BTreeMap::new();
    for path in paths {
        if let Ok(Some(root)) = trusted_pi_root(db, &path, None) {
            aliases.entry(root.to_string_lossy().into_owned()).or_insert(path);
        }
    }
    Ok(aliases)
}

/// Resolve an exact session ID or file to one indexed Pi transcript and pin
/// that file in argv. Letting the CLI do a second ID/prefix search could
/// choose a different project. Unknown sessions retain native trust behavior.
fn pi_resume_file(db: &Db, workspace: &str, selector: &str, root: &Path) -> Option<String> {
    let query = if Path::new(selector).is_absolute() {
        "SELECT session_id,file_path FROM sessions
         WHERE engine='pi' AND workspace_path IN (?1,?3) AND file_path=?2"
    } else {
        "SELECT session_id,file_path FROM sessions
         WHERE engine='pi' AND workspace_path IN (?1,?3) AND session_id=?2"
    };
    let (id, path): (String, String) = db.read().query_row(
        query, [workspace, selector, root.to_str()?], |row| Ok((row.get(0)?, row.get(1)?)),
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

#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PiTrustTarget {
    root: String,
    directory_id: String,
}

fn pi_target(db: &Db, id: &str, path: &str) -> Result<(PiTrustTarget, Option<String>), String> {
    let meta: Option<String> = db.read().query_row(
        "SELECT meta FROM workspaces WHERE id=?1 AND path=?2", [id, path], |row| row.get(0),
    ).map_err(|e| e.to_string())?;
    if remote_workspace_meta(meta.as_deref()) {
        return Err("Pi workspace trust is unavailable for WSL".into());
    }
    let (root, directory_id) = directory(path).map_err(|e| e.to_string())?;
    let root = root.into_os_string().into_string().map_err(|_| "workspace path is not UTF-8")?;
    Ok((PiTrustTarget { root, directory_id }, meta))
}

#[cfg(test)]
pub(crate) fn save_pi(db: &Db, id: &str, path: &str, trusted: bool) -> Result<bool, String> {
    let expected = trusted.then(|| pi_target(db, id, path).map(|(target, _)| target)).transpose()?;
    save_pi_checked(db, id, path, trusted, expected)
}

fn save_pi_checked(
    db: &Db, id: &str, path: &str, trusted: bool, expected: Option<PiTrustTarget>,
) -> Result<bool, String> {
    if !trusted {
        // Revocation also works when the directory has disappeared.
        db.0.lock().execute(
            "DELETE FROM pi_workspace_trust WHERE workspace_id=?1 AND path=?2", [id, path],
        ).map_err(|e| e.to_string())?;
        return Ok(false);
    }
    let expected = expected.ok_or("PI_WORKSPACE_CHANGED")?;
    let (current, meta) = pi_target(db, id, path).map_err(|_| "PI_WORKSPACE_CHANGED")?;
    if current != expected {
        return Err("PI_WORKSPACE_CHANGED".into());
    }
    // Recheck the registration in the same statement as the write, without
    // holding the DB lock across filesystem I/O.
    let changed = db.0.lock().execute(
        "INSERT INTO pi_workspace_trust(workspace_id,path,root,directory_id)
         SELECT id,path,?3,?4 FROM workspaces WHERE id=?1 AND path=?2 AND meta IS ?5
         ON CONFLICT(workspace_id) DO UPDATE SET path=excluded.path,
             root=excluded.root,directory_id=excluded.directory_id",
        params![id, path, current.root, current.directory_id, meta],
    ).map_err(|e| e.to_string())?;
    if changed != 1 {
        return Err("PI_WORKSPACE_CHANGED".into());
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
pub(crate) async fn prepare_pi_workspace_trust(
    db: tauri::State<'_, Arc<Db>>, workspace_id: String, workspace_path: String,
) -> Result<PiTrustTarget, String> {
    let db = Arc::clone(&db);
    tauri::async_runtime::spawn_blocking(move || {
        pi_target(&db, &workspace_id, &workspace_path).map(|(target, _)| target)
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn set_pi_workspace_trust(
    db: tauri::State<'_, Arc<Db>>, workspace_id: String, workspace_path: String, trusted: bool,
    expected: Option<PiTrustTarget>,
) -> Result<bool, String> {
    let db = Arc::clone(&db);
    tauri::async_runtime::spawn_blocking(move || save_pi_checked(&db, &workspace_id, &workspace_path, trusted, expected))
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

    #[test]
    fn direct_wsl_shares_do_not_require_a_transport_to_be_remote() {
        for path in [r"\\wsl$\Ubuntu\ws", "//WSL.Localhost/Ubuntu/ws", r"\\?\UNC\WSL$\Ubuntu\ws"] {
            assert!(wsl_share(path));
        }
        assert!(!wsl_share("//fileserver/wsl$/workspace"));
        assert!(!wsl_share("/local/wsl.localhost/ws"));
    }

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
        let (pending, _) = pi_target(&db, "a", path).unwrap();
        std::fs::rename(&root, scratch.path("old")).unwrap();
        assert!(!trusted());
        std::fs::create_dir(&root).unwrap();
        assert_eq!(save_pi_checked(&db, "a", path, true, Some(pending)).unwrap_err(), "PI_WORKSPACE_CHANGED");
        assert!(save_pi_checked(&db, "a", path, true, None).is_err());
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
        let (pending, _) = pi_target(&db, "alias", path).unwrap();
        std::fs::rename(&alias, scratch.path("old-link")).unwrap();
        assert!(create_dir_link(&alias, &b));
        assert!(save_pi_checked(&db, "alias", path, true, Some(pending)).is_err());
        assert!(pi_aliases(&db).unwrap().is_empty());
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
