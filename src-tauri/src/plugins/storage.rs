//! Generic per-plugin document storage.

mod documents;
mod migration;

pub(crate) use documents::write_text_at;
use documents::{list_at, read_text_at, remove_with_version_at};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone)]
pub(crate) struct StorageRoots {
    pub(crate) data: PathBuf,
    pub(crate) program: PathBuf,
}

impl StorageRoots {
    fn system() -> Result<Self, String> {
        Ok(Self {
            data: crate::paths::app_home(),
            program: crate::paths::program_dir()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StorageLocationKind {
    Data,
    Program,
    Custom,
}

impl StorageLocationKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Program => "program",
            Self::Custom => "custom",
        }
    }

    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "data" => Ok(Self::Data),
            "program" => Ok(Self::Program),
            "custom" => Ok(Self::Custom),
            _ => Err(format!("unknown storage location: {value}")),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StorageLocationSelection {
    pub(crate) kind: StorageLocationKind,
    pub(crate) path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedStorageLocation {
    pub kind: StorageLocationKind,
    pub display_path: String,
    pub writable: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredText {
    pub content: String,
    pub version: String,
}

pub(super) fn safe_relative_path(value: &str) -> Result<PathBuf, String> {
    if value.is_empty()
        || value.contains('\\')
        || value.contains("//")
        || value.contains(':')
        || value.contains('\0')
        || value.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(format!("unsafe relative path: {value:?}"));
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return Err(format!("absolute path is forbidden: {value}"));
    }
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err(format!("unsafe relative path: {value:?}"));
        };
        let name = name.to_string_lossy();
        let stem = name.split('.').next().unwrap_or("");
        let reserved = matches!(
            stem.to_ascii_uppercase().as_str(),
            "CON" | "PRN" | "AUX" | "NUL"
        ) || stem.get(..3).is_some_and(|prefix| {
            matches!(prefix.to_ascii_uppercase().as_str(), "COM" | "LPT")
                && stem
                    .as_bytes()
                    .get(3)
                    .is_some_and(|digit| matches!(digit, b'1'..=b'9'))
        });
        if name.ends_with('.') || name.ends_with(' ') || reserved {
            return Err(format!("unsafe relative path: {value:?}"));
        }
    }
    Ok(path.to_path_buf())
}

fn safe_prefix(value: Option<&str>) -> Result<Option<PathBuf>, String> {
    match value {
        None | Some("") => Ok(None),
        Some(value) => safe_relative_path(value).map(Some),
    }
}

fn authorize(state_path: &Path, id: &str) -> Result<(), String> {
    super::manifest::require_valid_id(id)?;
    let state = super::state::read_state(state_path)?;
    let record = state
        .plugins
        .get(id)
        .ok_or_else(|| format!("{id}: plugin is not installed"))?;
    if !record.enabled {
        return Err(format!("{id}: plugin is disabled"));
    }
    if record.quarantined {
        return Err(format!("{id}: plugin is quarantined"));
    }
    if !record.permissions.iter().any(|p| p == "plugin.storage") {
        return Err(format!("{id}: missing plugin.storage permission"));
    }
    Ok(())
}

fn selected_base(
    state_path: &Path,
    roots: &StorageRoots,
    id: &str,
) -> Result<(StorageLocationKind, PathBuf), String> {
    let state = super::state::read_state(state_path)?;
    match state.document_storage.get(id) {
        None => Ok((StorageLocationKind::Data, roots.data.clone())),
        Some(selection) => {
            let kind = StorageLocationKind::parse(&selection.kind)?;
            let base = match kind {
                StorageLocationKind::Data => roots.data.clone(),
                StorageLocationKind::Program => roots.program.clone(),
                StorageLocationKind::Custom => selection
                    .custom_path
                    .as_ref()
                    .map(PathBuf::from)
                    .ok_or_else(|| format!("{id}: custom storage path is missing"))?,
            };
            Ok((kind, base))
        }
    }
}

fn plugin_root(base: &Path, id: &str) -> PathBuf {
    base.join("plugin-data").join(id)
}
// A stable sibling of the document root survives document replacement,
// location migration and uninstall. Different host state files still open
// the same kernel lock when their selected physical root is shared.
fn document_lock_path(base: &Path, id: &str) -> Result<PathBuf, String> {
    let parent = base.join("plugin-data");
    fs::create_dir_all(&parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    let parent = dunce::canonicalize(&parent)
        .map_err(|e| format!("canonicalize {}: {e}", parent.display()))?;
    Ok(parent.join(format!(".{id}.documents.lock")))
}

fn lock_document_root(base: &Path, id: &str) -> Result<super::file_lock::FileLock, String> {
    super::file_lock::exclusive(&document_lock_path(base, id)?)
}

fn lock_migration_roots(
    old: &Path,
    new: &Path,
    id: &str,
) -> Result<
    (
        super::file_lock::FileLock,
        Option<super::file_lock::FileLock>,
    ),
    String,
> {
    let mut first = document_lock_path(old, id)?;
    let mut second = document_lock_path(new, id)?;
    // Canonical parent paths collapse junction/symlink aliases; Windows
    // ordering must also collapse case aliases to prevent AB/BA deadlocks.
    let key = |path: &Path| {
        let path = path.to_string_lossy().into_owned();
        if cfg!(windows) {
            path.to_lowercase()
        } else {
            path
        }
    };
    let first_key = key(&first);
    let second_key = key(&second);
    if first_key == second_key {
        return Ok((super::file_lock::exclusive(&first)?, None));
    }
    if first_key > second_key {
        std::mem::swap(&mut first, &mut second);
    }
    let first = super::file_lock::exclusive(&first)?;
    let second = super::file_lock::exclusive(&second)?;
    Ok((first, Some(second)))
}

fn is_existing_base_writable(base: &Path) -> bool {
    if !base.is_dir() {
        return false;
    }
    let probe = base.join(format!(".ccgui-write-probe-{}", uuid::Uuid::new_v4()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            fs::remove_file(probe).is_ok()
        }
        Err(_) => false,
    }
}

/// Canonicalize a selection that may not exist yet by resolving its deepest
/// existing ancestor and re-appending the missing components, so a not-yet-
/// created path cannot dodge `denied_grant_root` through a symlinked parent.
fn canonicalize_missing_tail(path: &Path) -> Result<PathBuf, String> {
    let mut missing: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cursor = path;
    loop {
        match fs::symlink_metadata(cursor) {
            Ok(_) => {
                let mut resolved = dunce::canonicalize(cursor)
                    .map_err(|e| format!("canonicalize {}: {e}", cursor.display()))?;
                for name in missing.iter().rev() {
                    resolved.push(name);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(parent) = cursor.parent() else {
                    return Ok(path.to_path_buf());
                };
                if let Some(name) = cursor.file_name() {
                    missing.push(name);
                }
                cursor = parent;
            }
            Err(error) => {
                return Err(format!("stat {}: {error}", cursor.display()));
            }
        }
    }
}

fn probe_writable(base: &Path) -> Result<(), String> {
    if base.exists() && !base.is_dir() {
        return Err(format!("{}: not a directory", base.display()));
    }
    fs::create_dir_all(base).map_err(|e| format!("mkdir {}: {e}", base.display()))?;
    let probe = base.join(format!(".ccgui-write-probe-{}", uuid::Uuid::new_v4()));
    let result = OpenOptions::new().write(true).create_new(true).open(&probe);
    match result {
        Ok(file) => {
            drop(file);
            fs::remove_file(&probe).map_err(|e| format!("remove {}: {e}", probe.display()))
        }
        Err(error) => Err(format!("{} is not writable: {error}", base.display())),
    }
}

fn get_location_at(
    state_path: &Path,
    roots: &StorageRoots,
    id: &str,
) -> Result<ResolvedStorageLocation, String> {
    let _state_guard = super::state::lock_state(state_path)?;
    authorize(state_path, id)?;
    let (kind, base) = selected_base(state_path, roots, id)?;
    let root = plugin_root(&base, id);
    Ok(ResolvedStorageLocation {
        kind,
        display_path: root.to_string_lossy().into_owned(),
        writable: is_existing_base_writable(&base),
    })
}

pub(crate) fn select_location_at(
    state_path: &Path,
    roots: &StorageRoots,
    id: &str,
    selection: StorageLocationSelection,
) -> Result<ResolvedStorageLocation, String> {
    select_location_at_with_writer(state_path, roots, id, selection, super::state::write_state)
}

fn select_location_at_with_writer(
    state_path: &Path,
    roots: &StorageRoots,
    id: &str,
    selection: StorageLocationSelection,
    write_state: impl FnOnce(&Path, &super::state::PluginsState) -> Result<(), String>,
) -> Result<ResolvedStorageLocation, String> {
    let _state_guard = super::state::lock_state(state_path)?;
    authorize(state_path, id)?;
    let new_base = resolve_selection_base(roots, &selection)?;
    // The picker is the consent surface, but the IPC boundary is the real
    // edge: a plugin submitting a path directly must not point its storage
    // base at the credential dirs, $HOME or the filesystem root. Same deny
    // baseline as the asset directory grant (assets.rs::denied_grant_root),
    // checked before any probe write.
    if matches!(selection.kind, StorageLocationKind::Custom)
        && super::assets::denied_grant_root(&canonicalize_missing_tail(&new_base)?)
    {
        return Err(format!(
            "refusing a sensitive storage location: {}",
            new_base.display()
        ));
    }
    probe_writable(&new_base)?;

    let mut state = super::state::read_state(state_path)?;
    let old_base = base_from_state(&state, roots, id)?;
    let old_root = plugin_root(&old_base, id);
    let new_root = plugin_root(&new_base, id);

    if roots_are_equivalent(&old_base, &new_base, id) {
        set_selection(&mut state, id, &selection, &new_base);
        write_state(state_path, &state)?;
        return resolved_location(selection.kind, new_root);
    }
    let _root_guards = lock_migration_roots(&old_base, &new_base, id)?;

    migration::migrate_tree(&old_root, &new_root, || {
        set_selection(&mut state, id, &selection, &new_base);
        write_state(state_path, &state)
    })?;
    resolved_location(selection.kind, new_root)
}

fn resolve_selection_base(
    roots: &StorageRoots,
    selection: &StorageLocationSelection,
) -> Result<PathBuf, String> {
    match selection.kind {
        StorageLocationKind::Data => Ok(roots.data.clone()),
        StorageLocationKind::Program => Ok(roots.program.clone()),
        StorageLocationKind::Custom => {
            let path = selection.path.as_deref().unwrap_or("").trim();
            if path.is_empty() {
                return Err("customPath is required for custom storage".into());
            }
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return Err("customPath must be absolute".into());
            }
            Ok(path)
        }
    }
}

fn base_from_state(
    state: &super::state::PluginsState,
    roots: &StorageRoots,
    id: &str,
) -> Result<PathBuf, String> {
    let Some(selection) = state.document_storage.get(id) else {
        return Ok(roots.data.clone());
    };
    match StorageLocationKind::parse(&selection.kind)? {
        StorageLocationKind::Data => Ok(roots.data.clone()),
        StorageLocationKind::Program => Ok(roots.program.clone()),
        StorageLocationKind::Custom => selection
            .custom_path
            .as_ref()
            .map(PathBuf::from)
            .ok_or_else(|| format!("{id}: custom storage path is missing")),
    }
}

fn set_selection(
    state: &mut super::state::PluginsState,
    id: &str,
    selection: &StorageLocationSelection,
    base: &Path,
) {
    state.document_storage.insert(
        id.to_string(),
        super::state::DocumentStorageSelection {
            kind: selection.kind.as_str().into(),
            custom_path: (selection.kind == StorageLocationKind::Custom)
                .then(|| base.to_string_lossy().into_owned()),
        },
    );
}

fn resolved_location(
    kind: StorageLocationKind,
    root: PathBuf,
) -> Result<ResolvedStorageLocation, String> {
    Ok(ResolvedStorageLocation {
        kind,
        display_path: root.to_string_lossy().into_owned(),
        writable: true,
    })
}

fn roots_are_equivalent(old_base: &Path, new_base: &Path, id: &str) -> bool {
    if plugin_root(old_base, id) == plugin_root(new_base, id) {
        return true;
    }
    match (fs::canonicalize(old_base), fs::canonicalize(new_base)) {
        (Ok(old), Ok(new)) => plugin_root(&old, id) == plugin_root(&new, id),
        _ => false,
    }
}

/// Windows marks junctions, symlinks and other mount points with the reparse
/// attribute, and `FileType::is_symlink` alone does not catch junctions.
fn is_reparse_point(path: &Path) -> Result<bool, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("stat {}: {error}", path.display())),
    };
    if metadata.file_type().is_symlink() {
        return Ok(true);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt; // FILE_ATTRIBUTE_REPARSE_POINT
        if metadata.file_attributes() & 0x400 != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// TOCTOU-hardened confinement: walk every existing component of `target`
/// under `root`, refusing reparse points (symlink/junction) and anything
/// whose canonical form leaves the canonical root. This runs again right
/// before each mutating operation, because a check performed once can be
/// raced by swapping a directory for a junction. A residual race remains for
/// the final component-to-syscall window; closing it needs handle-relative
/// opens, which is out of scope for this hardening pass.
///
/// `root` itself is not trusted either: the walk starts at the volume/share
/// prefix and descends through every ancestor of `root` (the last of which is
/// `root`), so a junction *above* the root cannot be followed before its
/// reparse attribute is discovered. Asset grants rely on this: they call
/// `confine_to_root(path, path)` to reject a path whose own ancestry leaves
/// the namespace it appears to live in.
pub(super) fn confine_to_root(root: &Path, target: &Path) -> Result<(), String> {
    let relative = target
        .strip_prefix(root)
        .map_err(|_| format!("path escapes plugin storage: {}", target.display()))?;
    let mut cursor = PathBuf::with_capacity(target.as_os_str().len());
    for component in root.components() {
        cursor.push(component);
        if !matches!(component, Component::Prefix(_)) && is_reparse_point(&cursor)? {
            return Err(format!(
                "path crosses a reparse point: {}",
                cursor.display()
            ));
        }
    }
    let canonical_root =
        fs::canonicalize(root).map_err(|e| format!("canonicalize {}: {e}", root.display()))?;
    for component in relative.components() {
        cursor.push(component);
        if is_reparse_point(&cursor)? {
            return Err(format!(
                "path crosses a reparse point: {}",
                cursor.display()
            ));
        }
        if !cursor.exists() {
            return Ok(()); // the rest of the path does not exist yet
        }
        let resolved = fs::canonicalize(&cursor)
            .map_err(|e| format!("canonicalize {}: {e}", cursor.display()))?;
        if !resolved.starts_with(&canonical_root) {
            return Err(format!("path escapes plugin storage: {}", cursor.display()));
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "status",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum WriteResult {
    Written { version: String },
    Conflict { current_version: Option<String> },
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "status",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum RemoveResult {
    Removed,
    Conflict { current_version: Option<String> },
}

#[tauri::command]
pub async fn plugin_document_storage_get_location(
    plugin_id: String,
) -> Result<ResolvedStorageLocation, String> {
    tauri::async_runtime::spawn_blocking(move || {
        get_location_at(
            &super::state::state_path(),
            &StorageRoots::system()?,
            &plugin_id,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plugin_document_storage_select_location(
    plugin_id: String,
    kind: StorageLocationKind,
    custom_path: Option<String>,
) -> Result<ResolvedStorageLocation, String> {
    tauri::async_runtime::spawn_blocking(move || {
        select_location_at(
            &super::state::state_path(),
            &StorageRoots::system()?,
            &plugin_id,
            StorageLocationSelection {
                kind,
                path: custom_path,
            },
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plugin_document_storage_read_text(
    plugin_id: String,
    relative_path: String,
) -> Result<Option<StoredText>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        read_text_at(
            &super::state::state_path(),
            &StorageRoots::system()?,
            &plugin_id,
            &relative_path,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plugin_document_storage_write_text_atomic(
    plugin_id: String,
    relative_path: String,
    content: String,
    expected_version: Option<String>,
) -> Result<WriteResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        write_text_at(
            &super::state::state_path(),
            &StorageRoots::system()?,
            &plugin_id,
            &relative_path,
            &content,
            expected_version,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plugin_document_storage_remove(
    plugin_id: String,
    relative_path: String,
    expected_version: Option<String>,
) -> Result<RemoveResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        remove_with_version_at(
            &super::state::state_path(),
            &StorageRoots::system()?,
            &plugin_id,
            &relative_path,
            expected_version.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plugin_document_storage_list(
    plugin_id: String,
    prefix: Option<String>,
) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        list_at(
            &super::state::state_path(),
            &StorageRoots::system()?,
            &plugin_id,
            prefix.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The document root a plugin's resources resolve against, following the
/// current location selection. Asset reads need the path without taking the
/// uninstall document lock, so this is deliberately lock-free: callers
/// re-resolve it after reading to detect a location switch mid-read.
pub(super) fn document_root_at(
    state_path: &Path,
    id: &str,
    roots: Option<&StorageRoots>,
) -> Result<PathBuf, String> {
    super::manifest::require_valid_id(id)?;
    let system_roots;
    let roots = match roots {
        Some(roots) => roots,
        None => {
            system_roots = StorageRoots::system()?;
            &system_roots
        }
    };
    let (_, base) = selected_base(state_path, roots, id)?;
    Ok(plugin_root(&base, id))
}

/// Held by uninstall from its preflight through state persistence. The caller
/// must acquire the state lock before this physical document-root lock.
pub(crate) struct DocumentsGuard {
    root: PathBuf,
    _lock: super::file_lock::FileLock,
}

pub(crate) fn lock_documents_at(
    state_path: &Path,
    id: &str,
    roots: Option<&StorageRoots>,
) -> Result<DocumentsGuard, String> {
    super::manifest::require_valid_id(id)?;
    let system_roots;
    let roots = match roots {
        Some(roots) => roots,
        None => {
            system_roots = StorageRoots::system()?;
            &system_roots
        }
    };
    let (_, base) = selected_base(state_path, roots, id)?;
    let lock = lock_document_root(&base, id)?;
    Ok(DocumentsGuard {
        root: plugin_root(&base, id),
        _lock: lock,
    })
}

pub(crate) fn assert_documents_deletable(guard: &DocumentsGuard) -> Result<(), String> {
    scan_for_reparse_points(&guard.root)
}

pub(crate) fn delete_plugin_documents(guard: &DocumentsGuard) -> Result<(), String> {
    assert_documents_deletable(guard)?;
    match fs::remove_dir_all(&guard.root) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("remove {}: {error}", guard.root.display())),
    }
}

/// Uninstall deletion refuses any tree that contains (or is) a reparse point:
/// on Windows `remove_dir_all` on a junction reaches outside the plugin root,
/// so this scan runs before anything is removed.
fn scan_for_reparse_points(root: &Path) -> Result<(), String> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if is_reparse_point(&dir)? {
            return Err(format!(
                "refusing to delete {}: it is a reparse point",
                dir.display()
            ));
        }
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&dir).map_err(|e| format!("list {}: {e}", dir.display()))? {
            stack.push(entry.map_err(|e| e.to_string())?.path());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

// The process fixture imports the stream writing trait via super::*.
#[cfg(test)]
use std::io::Write;
#[cfg(test)]
#[path = "storage_process_tests.rs"]
mod process_tests;
