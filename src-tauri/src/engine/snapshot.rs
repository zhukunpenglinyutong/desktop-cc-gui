//! Targeted undo for verified file writes. A run registers its identity at
//! launch; only a structured mutation event reads a file. Shell commands and
//! tools without enough evidence never turn a workspace diff into an undo.
mod persistence;
mod tools;

use super::fork::text_sha256_hex;
use crate::db::Db;
use crate::history::{self, TranscriptTurn};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, LazyLock, OnceLock},
    time::SystemTime,
};
use unicode_normalization::UnicodeNormalization;

const FILE_LIMIT: usize = 1024 * 1024;
const TURN_LIMIT: usize = 4 * 1024 * 1024;
const PATH_LIMIT: usize = 64;
// Bound even rejected observations. Overflow loses coverage, never a conflict.
const EVIDENCE_LIMIT: usize = 4 * PATH_LIMIT;

type ActiveTurn = Arc<Mutex<Turn>>;
static RUNS: LazyLock<Mutex<HashMap<String, ActiveTurn>>> = LazyLock::new(Mutex::default);

fn active_turns() -> Vec<ActiveTurn> {
    RUNS.lock().values().cloned().collect()
}

fn active_turn(run_id: &str) -> Option<ActiveTurn> {
    RUNS.lock().get(run_id).cloned()
}
// Serializes read/check/write with this app's other restores and observations.
static RESTORE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Stamp {
    hash: String,
    modified: SystemTime,
    mode: u32,
    // A copied file can have identical bytes, permissions and mtime. Old
    // manifests without identity cannot prove that a name still belongs to us.
    #[serde(default)]
    identity: Option<(u64, u64)>,
    #[serde(default)]
    security: Option<Security>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Security {
    owner: String,
    policy: String,
}

struct FileState {
    stamp: Stamp,
    bytes: Vec<u8>,
}

#[derive(Debug)]
struct SavedFile {
    before_security: Option<Security>,
    before: Option<(Vec<u8>, u32)>,
    after: Option<Stamp>,
}

struct Candidate {
    path: String,
    before: Option<FileState>,
    after_hash: Option<String>,
}

struct Turn {
    db: Arc<Db>,
    engine: String,
    workspace: PathBuf,
    root: OnceLock<Option<PathBuf>>,
    session_id: Option<String>,
    live_turn_id: String,
    codex_turn_id: Option<String>,
    codex_plans: tools::CodexPlans,
    tool_plans: HashMap<String, tools::ToolPlan>,
    tool_call_ids: HashSet<String>,
    started_at_ms: i64,
    completed_before_start: Option<i64>,
    evidence_id: Option<String>,
    prompt_hash: String,
    pending: HashMap<String, Vec<Candidate>>,
    files: BTreeMap<String, SavedFile>,
    touched_paths: HashSet<String>,
    targets: BTreeMap<String, PhysicalTarget>,
    path_evidence_complete: bool,
    skipped: HashSet<String>,
    incomplete: bool,
    settled: bool,
}

impl Turn {
    fn new(
        db: &Arc<Db>,
        engine: &str,
        workspace: &Path,
        session_id: Option<&str>,
        prompt: &str,
        live_turn_id: &str,
    ) -> Self {
        Self {
            db: Arc::clone(db),
            engine: engine.into(),
            workspace: workspace.into(),
            root: OnceLock::new(),
            session_id: session_id.map(str::to_owned),
            live_turn_id: live_turn_id.into(),
            codex_turn_id: None,
            codex_plans: tools::CodexPlans::default(),
            tool_plans: HashMap::new(),
            tool_call_ids: HashSet::new(),
            started_at_ms: persistence::now(),
            completed_before_start: persistence::completed_revision(db),
            evidence_id: None,
            prompt_hash: text_sha256_hex(prompt),
            pending: HashMap::new(),
            files: BTreeMap::new(),
            touched_paths: HashSet::new(),
            targets: BTreeMap::new(),
            path_evidence_complete: true,
            skipped: HashSet::new(),
            incomplete: false,
            settled: false,
        }
    }

    fn root(&self) -> Option<&Path> {
        self.root
            .get_or_init(|| dunce::canonicalize(&self.workspace).ok())
            .as_deref()
    }

    fn is_in_workspace(&self, root: &Path) -> bool {
        // A preview's workspace warning must not initialize another turn's
        // snapshot state before that turn observes a write.
        match self.root.get() {
            Some(resolved) => resolved.as_deref() == Some(root),
            None => dunce::canonicalize(&self.workspace).is_ok_and(|path| path == root),
        }
    }

    // A crash or failed clock write must not turn an observed mutation
    // into an apparently uninterrupted sequence of completed snapshots.
    fn begin_evidence(&mut self) {
        if self.evidence_id.is_none() {
            let id = uuid::Uuid::new_v4().to_string();
            if let Err(error) = persistence::begin(&self.db, &id) {
                self.path_evidence_complete = false;
                self.incomplete = true;
                eprintln!("[snapshot] could not record pending changes: {error}");
            } else {
                self.evidence_id = Some(id);
            }
        }
    }

    // Evidence is independent of the budget for reversible before-images.
    // Even a rejected write can invalidate another turn's absent after-image.
    fn note_touch(&mut self, raw: &str) -> Option<String> {
        self.begin_evidence();
        let path = self
            .root()
            .and_then(|root| relative_path(&self.workspace, root, raw));
        let Some(path) = path else {
            self.mark_path_evidence_incomplete();
            return None;
        };
        if self.touched_paths.len() >= EVIDENCE_LIMIT && !self.touched_paths.contains(&path) {
            self.mark_path_evidence_incomplete();
            return None;
        }
        self.touched_paths.insert(path.clone());
        let Some(target) = self
            .root()
            .and_then(|root| PhysicalTarget::observe(root, &path))
        else {
            self.mark_path_evidence_incomplete();
            self.skip(path);
            return None;
        };
        if let Some(previous) = self.targets.get(&path) {
            if previous.parent != target.parent {
                self.mark_path_evidence_incomplete();
                self.skip(path);
                return None;
            }
        } else {
            self.targets.insert(path.clone(), target);
        }
        Some(path)
    }

    fn mark_path_evidence_incomplete(&mut self) {
        self.begin_evidence();
        self.path_evidence_complete = false;
        self.incomplete = true;
    }

    fn skip(&mut self, path: String) {
        self.touched_paths.insert(path.clone());
        let rejected = self.targets.get(&path);
        self.files.retain(|existing, _| {
            existing != &path
                && !rejected
                    .zip(self.targets.get(existing))
                    .is_some_and(|(a, b)| a.overlaps(b))
        });
        self.skipped.insert(path);
        self.incomplete = true;
    }

    fn alias(&self, left: &str, right: &str) -> bool {
        self.targets
            .get(left)
            .zip(self.targets.get(right))
            .is_none_or(|(a, b)| a.overlaps(b))
    }

    fn observing_bytes(&self) -> usize {
        self.pending
            .values()
            .flatten()
            .filter_map(|c| c.before.as_ref().map(|f| f.bytes.len()))
            .chain(
                self.files
                    .values()
                    .filter_map(|f| f.before.as_ref().map(|(b, _)| b.len())),
            )
            .sum()
    }

    fn prepare(&mut self, id: &str, raw: &str, mutation: tools::Mutation<'_>) {
        let Some(path) = self.note_touch(raw) else {
            return;
        };
        self.prepare_path(id, path, mutation);
    }

    fn prepare_path(&mut self, id: &str, path: String, mutation: tools::Mutation<'_>) {
        if self.skipped.contains(&path) {
            return;
        }
        // Duplicate start/args notifications are common. A second distinct
        // in-flight write to the same path has no unambiguous before image.
        if self
            .pending
            .get(id)
            .is_some_and(|files| files.iter().any(|f| f.path == path))
        {
            return;
        }
        if self.pending.values().flatten().any(|f| f.path == path) {
            self.skip(path);
            return;
        }
        if self.files.len() + self.pending.values().map(Vec::len).sum::<usize>() >= PATH_LIMIT {
            self.skip(path);
            return;
        }
        let root = self.root().expect("normalized touch has a workspace");
        let candidate = read_file(root, &path).ok().and_then(|before| {
            let (before, after_hash) = mutation.expected(before)?;
            (self.observing_bytes() + before.as_ref().map_or(0, |file| file.bytes.len())
                <= TURN_LIMIT)
                .then(|| Candidate {
                    path: path.clone(),
                    before,
                    after_hash,
                })
        });
        if let Some(candidate) = candidate {
            self.pending.entry(id.into()).or_default().push(candidate);
        } else {
            self.skip(path);
        }
    }

    fn complete(&mut self, id: &str, success: bool) {
        let Some(files) = self.pending.remove(id) else {
            return;
        };
        for Candidate {
            path,
            before,
            after_hash,
        } in files
        {
            if self.skipped.contains(&path) {
                continue;
            }
            let root = self.root().map(|root| {
                let path: &std::path::Path = root.as_ref();
                path.to_path_buf()
            });
            let skipped_alias = self.skipped.iter().any(|skipped| {
                skipped != &path
                    && match root
                        .as_deref()
                        .and_then(|root| same_file(root, skipped, &path))
                    {
                        Some(same) => same,
                        None => self.alias(skipped, &path),
                    }
            });
            if skipped_alias {
                self.skip(path);
                continue;
            }
            let current = self.root().and_then(|root| read_file(root, &path).ok());
            let Some(current) = current else {
                self.skip(path);
                continue;
            };
            let before_hash = before.as_ref().map(|file| &file.stamp.hash);
            let current_hash = current.as_ref().map(|file| &file.stamp.hash);
            if current_hash == before_hash {
                // A tool notification can arrive after the actual write.
                // Without a distinguishable before image the file stays put.
                // Retain successful observations as conflicts even when the
                // write is not visible yet: a later deletion must not make an
                // older turn's absent after-image look safe to restore.
                if success {
                    self.skip(path);
                }
                continue;
            }
            if !success || current_hash != after_hash.as_ref() {
                self.skip(path);
                continue;
            }
            let after = current.map(|file| file.stamp);
            let mut same_entries = Vec::new();
            let mut unresolved_aliases = Vec::new();
            for existing in self.files.keys().cloned().collect::<Vec<_>>() {
                if existing == path {
                    same_entries.push(existing);
                    continue;
                }
                match root
                    .as_deref()
                    .and_then(|root| same_file(root, &existing, &path))
                {
                    Some(true) => same_entries.push(existing),
                    Some(false) => {}
                    None if self.alias(&existing, &path) => {
                        unresolved_aliases.push(existing);
                    }
                    None => {}
                }
            }
            if !unresolved_aliases.is_empty() || same_entries.len() > 1 {
                for alias in same_entries.into_iter().chain(unresolved_aliases) {
                    if alias != path {
                        self.skip(alias);
                    }
                }
                self.skip(path);
                continue;
            }
            if let Some(existing) = same_entries.pop() {
                let earlier = self
                    .files
                    .get_mut(&existing)
                    .expect("matched snapshot entry");
                if earlier.after.as_ref() == before.as_ref().map(|file| &file.stamp) {
                    earlier.after = after;
                } else {
                    self.skip(existing);
                    self.skip(path);
                }
            } else {
                self.files.insert(
                    path,
                    SavedFile {
                        before_security: before.as_ref().and_then(|f| f.stamp.security.clone()),
                        before: before.map(|file| (file.bytes, file.stamp.mode)),
                        after,
                    },
                );
            }
        }
    }
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn same_file<P: AsRef<std::path::Path>, Q: AsRef<std::path::Path>>(
    root: &std::path::Path,
    left: P,
    right: Q,
) -> Option<bool> {
    let left = root.join(left.as_ref());
    let right = root.join(right.as_ref());
    if left == right {
        return Some(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let left = std::fs::metadata(left).ok()?;
        let right = std::fs::metadata(right).ok()?;
        Some(left.dev() == right.dev() && left.ino() == right.ino())
    }
    #[cfg(windows)]
    {
        let left = std::fs::canonicalize(left).ok()?;
        let right = std::fs::canonicalize(right).ok()?;
        Some(left == right)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (left, right);
        None
    }
}

pub(super) fn start(
    db: &Arc<Db>,
    run_id: &str,
    engine: &str,
    workspace: &Path,
    session_id: Option<&str>,
    prompt: &str,
    live_turn_id: &str,
) {
    let _restore = RESTORE.lock();
    let turn = Turn::new(db, engine, workspace, session_id, prompt, live_turn_id);
    RUNS.lock()
        .insert(run_id.into(), Arc::new(Mutex::new(turn)));
}

pub(super) fn identify(run_id: &str, session_id: &str) {
    let _restore = RESTORE.lock();
    let Some(active) = active_turn(run_id) else {
        return;
    };
    let mut turn = active.lock();
    turn.session_id = Some(session_id.into());
    if turn.settled {
        persist_finished(run_id, &active, &mut turn);
    }
}

pub(super) fn finish(run_id: &str, exiting: bool) {
    let _restore = RESTORE.lock();
    let Some(active) = active_turn(run_id) else {
        return;
    };
    let mut turn = active.lock();
    turn.settled = true;
    if turn.session_id.is_some() || exiting {
        persist_finished(run_id, &active, &mut turn);
    }
}

fn persist_finished(run_id: &str, active: &ActiveTurn, turn: &mut Turn) {
    {
        let mut runs = RUNS.lock();
        if !runs
            .get(run_id)
            .is_some_and(|current| Arc::ptr_eq(current, active))
        {
            return;
        }
        runs.remove(run_id);
    }
    persist(turn);
}

pub(crate) fn prune_at_start(db: &Arc<Db>) {
    let db = Arc::clone(db);
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = persistence::prune(&db, &crate::paths::app_home()) {
            eprintln!("[snapshot] could not prune old changes: {error}");
        }
    });
}

pub(super) fn discard(run_id: &str) {
    let _restore = RESTORE.lock();
    RUNS.lock().remove(run_id);
}

fn persist(turn: &mut Turn) {
    // A run can exit before the engine has supplied a session id. Its
    // mutations still invalidate snapshots in this workspace.
    let session_id = turn.session_id.take().unwrap_or_default();
    let pending: Vec<_> = turn
        .pending
        .drain()
        .flat_map(|(_, files)| files.into_iter().map(|f| f.path))
        .collect();
    for path in pending {
        turn.skip(path);
    }
    #[cfg(not(test))]
    let home = crate::paths::app_home();
    #[cfg(test)]
    let home = PathBuf::from(turn.db.read().path().expect("test snapshot database"))
        .parent()
        .unwrap()
        .to_owned();
    if let Err(error) = persistence::save(turn, &session_id, &home) {
        eprintln!("[snapshot] could not save turn changes: {error}");
    }
}

pub(super) fn observe(run_id: &str, event: &super::EngineEvent) {
    if !matches!(event, super::EngineEvent::Message { role, .. } if role == "tool")
        && !matches!(event, super::EngineEvent::ToolSettled { .. })
    {
        return;
    }
    let _restore = RESTORE.lock();
    if let Some(active) = active_turn(run_id) {
        let mut turn = active.lock();
        if !turn.settled {
            tools::observe(&mut turn, event);
        }
    }
}

pub(super) fn identify_codex_turn(run_id: &str, turn_id: &str) {
    if let Some(turn) = active_turn(run_id) {
        turn.lock().codex_turn_id = Some(turn_id.into());
    }
}

pub(super) fn codex_changes(run_id: &str, item: &serde_json::Value, completed: bool) {
    let _restore = RESTORE.lock();
    if let Some(turn) = active_turn(run_id) {
        tools::codex_changes(&mut turn.lock(), item, completed);
    }
}

/// A host-side ACP write is observed immediately before and after the actual
/// file operation, without relying on when the CLI emits tool messages.
pub(super) fn acp_write<T>(
    run_id: &str,
    path: &Path,
    content: &str,
    write: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _restore = RESTORE.lock();
    let id = "host write";
    if let Some(active) = active_turn(run_id) {
        let mut turn = active.lock();
        if let Some(relative) = turn
            .root()
            .and_then(|root| relative_path(&turn.workspace, root, &path.to_string_lossy()))
        {
            for files in turn.pending.values_mut() {
                files.retain(|candidate| candidate.path != relative);
            }
        }
        turn.prepare(id, &path.to_string_lossy(), tools::Mutation::Write(content));
        let result = write();
        turn.complete(id, result.is_ok());
        return result;
    }
    write()
}

fn relative_path(workspace: &Path, root: &Path, raw: &str) -> Option<String> {
    if raw.len() > 4096 {
        return None;
    }
    let candidate = dunce::simplified(Path::new(raw));
    let local = if candidate.is_absolute() {
        candidate
            .strip_prefix(dunce::simplified(workspace))
            .or_else(|_| candidate.strip_prefix(root))
            .ok()?
    } else {
        candidate
    };
    let mut parts = Vec::new();
    for component in local.components() {
        let part = match component {
            Component::CurDir => continue,
            Component::Normal(part) => part,
            _ => return None,
        };
        let part = part.to_str()?;
        if part.eq_ignore_ascii_case(".git") || part.contains([':', '\\']) {
            return None;
        }
        #[cfg(windows)]
        if part.ends_with(['.', ' ']) {
            return None;
        }
        parts.push(part);
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn reparse_point(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

fn target(root: &Path, relative: &str) -> io::Result<PathBuf> {
    if relative_path(root, root, relative).as_deref() != Some(relative) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let root_meta = fs::symlink_metadata(root)?;
    if !root_meta.is_dir() || reparse_point(&root_meta) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut path = root.to_path_buf();
    let mut parts = relative.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta)
                if !reparse_point(&meta)
                    && if parts.peek().is_some() {
                        meta.is_dir()
                    } else {
                        meta.is_file()
                    } => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => return Err(io::ErrorKind::InvalidInput.into()),
            Err(error) => return Err(error),
        }
    }
    Ok(path)
}

fn permission_mode(meta: &Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        u32::from(meta.permissions().readonly())
    }
}

// Atomic replacement would split a hard-link set, and unlinking one of
// several names cannot be undone from a byte snapshot. Check the open file,
// not just a path that may have been replaced while we were reading it.
fn single_link_id(file: &File) -> io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        if meta.nlink() == 1 {
            return Ok((meta.dev() as u64, meta.ino()));
        }
    }
    #[cfg(windows)]
    {
        let (identity, links) = windows_identity(file)?;
        if links == 1 {
            return Ok(identity);
        }
    }
    Err(io::Error::other("snapshot requires a single-link file"))
}

fn unsafe_policy() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "unsupported snapshot security metadata",
    )
}

#[cfg(unix)]
fn current_owner() -> io::Result<String> {
    // SAFETY: these calls return the effective credentials of this process.
    Ok(unsafe { format!("{}:{}", libc::geteuid(), libc::getegid()) })
}

#[cfg(unix)]
fn security(file: &File) -> io::Result<Security> {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    let meta = file.metadata()?;
    let owner = format!("{}:{}", meta.uid(), meta.gid());
    if owner != current_owner()? || permission_mode(&meta) & !0o777 != 0 {
        return Err(unsafe_policy());
    }
    // Mode bits alone cannot bound access with named grants/denials. In
    // particular a group mode may be an ACL mask. Reject unknown ACLs on
    // both the observed inode and the empty staging inode, before any write.
    #[cfg(target_os = "linux")]
    {
        // SAFETY: read the size only, from a live descriptor and static name.
        let size = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                c"system.posix_acl_access".as_ptr(),
                std::ptr::null_mut(),
                0,
            )
        };
        if size >= 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ENODATA) {
            return Err(unsafe_policy());
        }
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn acl_get_fd(fd: libc::c_int) -> *mut libc::c_void;
            fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
        }
        // SAFETY: Darwin returns an owned ACL, or ENOENT for no extended ACL.
        let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
        if !acl.is_null() {
            unsafe {
                acl_free(acl);
            }
            return Err(unsafe_policy());
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
            return Err(unsafe_policy());
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return Err(unsafe_policy());
    Ok(Security {
        owner,
        policy: "unix-mode".into(),
    })
}

#[cfg(windows)]
mod native_security {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::{
        core::BOOL,
        Win32::{
            Foundation::HANDLE,
            Security::*,
            Storage::FileSystem::FILE_ALL_ACCESS,
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        },
    };

    fn with_user<T>(use_sid: impl FnOnce(PSID, HANDLE) -> io::Result<T>) -> io::Result<T> {
        // SAFETY: the process token and aligned TOKEN_USER buffer outlive
        // the closure. No token or SID is persisted. Only a digest is stored.
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_DUPLICATE,
                &mut token,
            )
            .map_err(io::Error::other)?;
            let token = OwnedHandle::from_raw_handle(token.0);
            let mut data = [0usize; 32];
            let mut size = 0;
            let handle = HANDLE(token.as_raw_handle());
            GetTokenInformation(
                handle,
                TokenUser,
                Some(data.as_mut_ptr().cast()),
                std::mem::size_of_val(&data) as u32,
                &mut size,
            )
            .map_err(io::Error::other)?;
            use_sid((*data.as_ptr().cast::<TOKEN_USER>()).User.Sid, handle)
        }
    }

    fn owner_key(user: PSID) -> String {
        // SAFETY: with_user supplies a valid SID inside its live token buffer.
        unsafe {
            hash(std::slice::from_raw_parts(
                user.0.cast::<u8>(),
                GetLengthSid(user) as usize,
            ))
        }
    }

    pub(super) fn current_owner() -> io::Result<String> {
        with_user(|user, _| Ok(owner_key(user)))
    }

    pub(super) fn security(file: &File) -> io::Result<Security> {
        inspect(file, false)
    }

    fn inspect(file: &File, private: bool) -> io::Result<Security> {
        // Only replace a file owned by the editing user who already has
        // effective full access. The stage grants that user alone full access;
        // an owner match by itself would not account for an explicit deny.
        with_user(|user, token| unsafe {
            let handle = HANDLE(file.as_raw_handle());
            let flags = (OWNER_SECURITY_INFORMATION
                | GROUP_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION)
                .0;
            let mut size = 0;
            let _ = GetKernelObjectSecurity(handle, flags, None, 0, &mut size);
            if size == 0 || size > 128 * 1024 {
                return Err(unsafe_policy());
            }
            let mut data = vec![0u32; (size as usize).div_ceil(4)];
            let descriptor = PSECURITY_DESCRIPTOR(data.as_mut_ptr().cast());
            GetKernelObjectSecurity(handle, flags, Some(descriptor), size, &mut size)
                .map_err(io::Error::other)?;
            let mut owner = PSID::default();
            GetSecurityDescriptorOwner(descriptor, &mut owner, &mut BOOL::default())
                .map_err(io::Error::other)?;
            EqualSid(owner, user).map_err(|_| unsafe_policy())?;
            if private {
                // A filesystem can accept a descriptor at creation without
                // enforcing it. Check the actual DACL before writing bytes.
                let mut control = Default::default();
                GetSecurityDescriptorControl(descriptor, &mut control, &mut 0)
                    .map_err(io::Error::other)?;
                let mut present = BOOL::default();
                let mut acl = std::ptr::null_mut();
                GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut BOOL::default())
                    .map_err(io::Error::other)?;
                if control & SE_DACL_PROTECTED.0 == 0
                    || !present.as_bool()
                    || acl.is_null()
                    || (*acl).AceCount != 1
                {
                    return Err(unsafe_policy());
                }
                let mut entry = std::ptr::null_mut();
                GetAce(acl, 0, &mut entry).map_err(io::Error::other)?;
                // ACCESS_ALLOWED_ACE_TYPE is zero. No inheritance flags or
                // other principals are permitted on a staging file.
                let header = &*entry.cast::<ACE_HEADER>();
                if header.AceType != 0 || header.AceFlags != 0 {
                    return Err(unsafe_policy());
                }
                let ace = entry.cast::<ACCESS_ALLOWED_ACE>();
                EqualSid(PSID(std::ptr::addr_of_mut!((*ace).SidStart).cast()), user)
                    .map_err(|_| unsafe_policy())?;
            }
            let mut client = HANDLE::default();
            DuplicateToken(token, SecurityImpersonation, &mut client).map_err(io::Error::other)?;
            let client = OwnedHandle::from_raw_handle(client.0);
            let mut privileges = [0u64; 64];
            let mut length = std::mem::size_of_val(&privileges) as u32;
            let mut granted = 0;
            let mut allowed = BOOL::default();
            AccessCheck(
                descriptor,
                HANDLE(client.as_raw_handle()),
                FILE_ALL_ACCESS.0,
                &GENERIC_MAPPING::default(),
                Some(privileges.as_mut_ptr().cast()),
                &mut length,
                &mut granted,
                &mut allowed,
            )
            .map_err(io::Error::other)?;
            if !allowed.as_bool() || granted != FILE_ALL_ACCESS.0 {
                return Err(unsafe_policy());
            }
            let policy = hash(std::slice::from_raw_parts(
                data.as_ptr().cast::<u8>(),
                size as usize,
            ));
            Ok(Security {
                owner: owner_key(user),
                policy,
            })
        })
    }

    pub(super) fn private_file(path: &Path) -> io::Result<File> {
        use std::os::windows::ffi::OsStrExt;
        use windows::{
            core::PCWSTR,
            Win32::Storage::FileSystem::{
                CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
            },
        };
        // Install a protected, single-user DACL at creation. An inherited
        // grant would allow another reader to open the file before lockdown.
        with_user(|user, _| unsafe {
            let mut storage = [0u32; 32];
            let acl = storage.as_mut_ptr().cast::<ACL>();
            InitializeAcl(acl, std::mem::size_of_val(&storage) as u32, ACL_REVISION)
                .and_then(|()| AddAccessAllowedAce(acl, ACL_REVISION, FILE_ALL_ACCESS.0, user))
                .map_err(io::Error::other)?;
            let mut descriptor = SECURITY_DESCRIPTOR::default();
            let sd = PSECURITY_DESCRIPTOR(std::ptr::addr_of_mut!(descriptor).cast());
            InitializeSecurityDescriptor(sd, 1).map_err(io::Error::other)?;
            SetSecurityDescriptorOwner(sd, Some(user), false).map_err(io::Error::other)?;
            SetSecurityDescriptorDacl(sd, true, Some(acl), false).map_err(io::Error::other)?;
            SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
                .map_err(io::Error::other)?;
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            let wide = path
                .as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>();
            let file = CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_ALL_ACCESS.0,
                FILE_SHARE_DELETE,
                Some(&attributes),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map_err(io::Error::other)?;
            let file = File::from_raw_handle(file.0);
            if let Err(error) = inspect(&file, true) {
                drop(file);
                let _ = fs::remove_file(path);
                return Err(error);
            }
            Ok(file)
        })
    }
}
#[cfg(windows)]
use native_security::{current_owner, private_file, security};

#[cfg(unix)]
fn private_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if let Err(error) = security(&file) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(file)
}

fn read_file(root: &Path, relative: &str) -> io::Result<Option<FileState>> {
    let path = target(root, relative)?;
    let file = match File::open(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > FILE_LIMIT as u64 || reparse_point(&meta) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let identity = single_link_id(&file)?;
    let policy = security(&file)?;
    let mut bytes = Vec::new();
    (&file)
        .take((FILE_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    let after = fs::symlink_metadata(&path)?;
    if bytes.len() > FILE_LIMIT
        || bytes.len() as u64 != meta.len()
        || after.modified()? != meta.modified()?
        || after.len() != meta.len()
        || permission_mode(&after) != permission_mode(&meta)
        || reparse_point(&after)
        || single_link_id(&File::open(&path)?)? != identity
        || security(&file)? != policy
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(FileState {
        stamp: Stamp {
            hash: hash(&bytes),
            modified: meta.modified()?,
            mode: permission_mode(&meta),
            identity: Some(identity),
            security: Some(policy),
        },
        bytes,
    }))
}

fn stamp_matches(root: &Path, path: &str, expected: Option<&Stamp>) -> bool {
    // Do not clear a Windows read-only attribute to replace or delete a
    // user's file. Preview and final publication must agree on this.
    #[cfg(windows)]
    if expected.is_some_and(|stamp| stamp.mode != 0) {
        return false;
    }
    read_file(root, path).is_ok_and(|file| file.as_ref().map(|file| &file.stamp) == expected)
}

#[cfg(windows)]
fn windows_identity(file: &File) -> io::Result<((u64, u64), u32)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle and output buffer live throughout the call.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(io::Error::other)?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((
        (u64::from(info.dwVolumeSerialNumber), index),
        info.nNumberOfLinks,
    ))
}

// This key is for exclusion only. Never pass its resolved spelling to target()
// or restore_file: a directory symlink can identify a competing write but
// cannot grant permission to follow it during restore.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct PhysicalTarget {
    parent: (u64, u64),
    leaf: String,
    sensitive: bool,
}

impl PhysicalTarget {
    fn observe(root: &Path, relative: &str) -> Option<Self> {
        let path = root.join(relative);
        let parent = path.parent()?;
        let leaf = path.file_name()?.to_str()?.to_owned();
        #[cfg(windows)]
        let id = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
            let dir = OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                .open(parent)
                .ok()?;
            windows_identity(&dir).ok()?.0
        };
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::metadata(parent).ok()?;
            if !meta.is_dir() {
                return None;
            }
            (meta.dev() as u64, meta.ino())
        };
        #[cfg(not(any(unix, windows)))]
        let id = None?;
        // Probe an existing entry without creating anything. An absent leaf,
        // failed lookup or ambiguous case policy must never prove inequality.
        let sensitive = case_sensitive(parent, &leaf);
        Some(Self {
            parent: id,
            leaf,
            sensitive,
        })
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.parent == other.parent
            && (self.leaf == other.leaf
                || (!(self.sensitive && other.sensitive)
                    && folded(&self.leaf) == folded(&other.leaf)))
    }

    fn still_at(&self, root: &Path, path: &str) -> bool {
        Self::observe(root, path)
            .is_some_and(|now| now.parent == self.parent && now.leaf == self.leaf)
    }
}

fn folded(name: &str) -> String {
    // Full mappings expand e.g. ß and ligatures. Uppercasing after lowering
    // also unifies final sigma with medial sigma. Normalize on both sides.
    name.nfd()
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .nfd()
        .collect()
}

fn case_sensitive(parent: &Path, leaf: &str) -> bool {
    if fs::symlink_metadata(parent.join(leaf)).is_err() {
        return false;
    }
    // Unicode case mappings differ between filesystems. Only use an
    // unambiguous ASCII case pair to establish sensitivity.
    for (i, c) in leaf.char_indices() {
        if !c.is_ascii_alphabetic() {
            continue;
        }
        let opposite = if c.is_uppercase() {
            c.to_ascii_lowercase()
        } else {
            c.to_ascii_uppercase()
        };
        let mut variant = leaf.to_string();
        variant.replace_range(i..i + 1, &opposite.to_string());
        return fs::symlink_metadata(parent.join(variant))
            .is_err_and(|err| err.kind() == io::ErrorKind::NotFound);
    }
    false
}

fn other_writes(db: &Db, target: &PhysicalTarget) -> bool {
    active_turns().into_iter().any(|active| {
        let turn = active.lock();
        // A settled turn can still be waiting for its native identity.
        turn.targets.values().any(|other| target.overlaps(other))
            || (!turn.path_evidence_complete && {
                let path = db.read().path().map(str::to_owned);
                path.is_none() || path.as_deref() == turn.db.read().path()
            })
    })
}

fn local_workspace(db: &Db, workspace: &str) -> Result<PathBuf, String> {
    if super::wsl_transport::transport_for_workspace(db, workspace).is_some()
        || !Path::new(workspace).is_absolute()
    {
        return Err("snapshots require a local workspace".into());
    }
    let root = dunce::canonicalize(workspace).map_err(|error| error.to_string())?;
    if db
        .workspace_paths()?
        .iter()
        .any(|path| dunce::canonicalize(path).is_ok_and(|registered| root.starts_with(registered)))
    {
        Ok(root)
    } else {
        Err("snapshot workspace is not registered".into())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotAnchor {
    user_text_sha256: String,
    transcript_timestamp: Option<String>,
    live_turn_id: Option<String>,
}

fn transcript_turns(
    db: &Db,
    engine: &str,
    session_id: &str,
    codex_turn_id: Option<&str>,
    tool_call_ids: &HashSet<String>,
) -> Result<Vec<TranscriptTurn>, String> {
    let source = history::reader::session_file_path(db, engine, session_id)?;
    let (accepted_frames, _) = db.accepted_internal_frames(engine, session_id)?;
    history::transcript_turns(
        engine,
        &source,
        &accepted_frames,
        codex_turn_id,
        tool_call_ids,
    )
}

fn transcript_key(timestamp: &str, prompt_hash: &str) -> String {
    text_sha256_hex(&format!("{timestamp}\n{prompt_hash}"))
}

fn matching_transcript_turn<'a>(
    turns: &'a [TranscriptTurn],
    key: &str,
    prompt_hash: &str,
) -> Option<&'a TranscriptTurn> {
    let mut matches = turns.iter().filter(|turn| {
        turn.prompt_hash == prompt_hash
            && turn
                .timestamp
                .as_ref()
                .is_some_and(|timestamp| transcript_key(timestamp, prompt_hash) == key)
    });
    let selected = matches.next()?;
    matches.next().is_none().then_some(selected)
}

fn captured_turn_key(turn: &Turn, session_id: &str) -> Option<(String, String)> {
    // AGY's SQLite steps and DSH's visible messages lack tool-call receipts.
    if matches!(turn.engine.as_str(), "agy" | "dsh")
        || (turn.codex_turn_id.is_none() && turn.tool_call_ids.is_empty())
    {
        return None;
    }
    let finished_at_ms = persistence::now();
    let turns = transcript_turns(
        &turn.db,
        &turn.engine,
        session_id,
        turn.codex_turn_id.as_deref(),
        &turn.tool_call_ids,
    )
    .ok()?;
    let mut observed = turns.iter().filter(|candidate| candidate.observed);
    let candidate = observed.next()?;
    if candidate.prompt_hash != turn.prompt_hash || observed.next().is_some() {
        return None;
    }
    let timestamp = candidate.timestamp.as_deref()?;
    if turn.codex_turn_id.is_none() {
        // A tool ID locates its transcript entry. With concurrent native
        // sends, it may be interleaved after another user's entry.
        let during_run = |ts: &str| {
            history::parse_ts_ms_str(ts).is_some_and(|ms| {
                let start = if ms % 1_000 == 0 {
                    turn.started_at_ms.div_euclid(1_000) * 1_000
                } else {
                    turn.started_at_ms
                };
                (start..=finished_at_ms).contains(&ms)
            })
        };
        if !during_run(timestamp)
            || turns
                .iter()
                .filter(|row| row.timestamp.as_deref().is_some_and(during_run))
                .count()
                != 1
        {
            return None;
        }
    }
    let key = transcript_key(timestamp, &turn.prompt_hash);
    let matched = matching_transcript_turn(&turns, &key, &turn.prompt_hash)?;
    Some((key, matched.evidence.clone()?))
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoPreview {
    available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcript_timestamp: Option<String>,
    files: Vec<String>,
    conflicts: Vec<String>,
    incomplete: bool,
    other_running: bool,
}

#[derive(Default, Serialize)]
pub struct UndoReport {
    reverted: Vec<String>,
    conflicts: Vec<String>,
}

fn preview(
    db: &Db,
    home: &Path,
    engine: &str,
    session_id: &str,
    root: &Path,
    anchor: &SnapshotAnchor,
) -> Result<UndoPreview, String> {
    let _restore = RESTORE.lock();
    let other_running = active_turns().into_iter().any(|active| {
        let turn = active.lock();
        !turn.settled
            && (turn.engine != engine || turn.session_id.as_deref() != Some(session_id))
            && turn.is_in_workspace(root)
    });
    let Some(saved) = persistence::load(db, home, root, engine, session_id, anchor)? else {
        return Ok(UndoPreview {
            other_running,
            ..UndoPreview::default()
        });
    };
    let mut result = UndoPreview {
        available: true,
        transcript_timestamp: saved.transcript_timestamp,
        incomplete: saved.incomplete,
        other_running,
        conflicts: saved.skipped,
        ..UndoPreview::default()
    };
    for (path, file) in saved.files {
        let physical = &saved.targets[&path];
        if file.security_supported()
            && physical.still_at(root, &path)
            && !other_writes(db, physical)
            && stamp_matches(root, &path, file.after.as_ref())
        {
            result.files.push(path);
        } else {
            result.conflicts.push(path);
        }
    }
    result.conflicts.sort();
    result.conflicts.dedup();
    Ok(result)
}

fn restore_file(
    root: &Path,
    relative: &str,
    before: Option<(Vec<u8>, u32)>,
    after: Option<&Stamp>,
) -> io::Result<()> {
    let path = target(root, relative)?;
    let location = PhysicalTarget::observe(root, relative).ok_or_else(unsafe_policy)?;
    let Some((bytes, mode)) = before else {
        return if after.is_some() && stamp_matches(root, relative, after) {
            fs::remove_file(path)
        } else {
            Err(io::ErrorKind::AlreadyExists.into())
        };
    };
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let temporary = parent.join(format!(".ccgui-undo-{}", uuid::Uuid::new_v4()));
    let mut file = private_file(&temporary)?;
    let result = (|| {
        let staged = single_link_id(&file)?;
        let staging_security = security(&file)?;
        #[cfg(unix)]
        if mode & !0o777 != 0 || after.is_some_and(|stamp| stamp.mode & !0o777 != 0) {
            return Err(unsafe_policy());
        }
        file.write_all(&bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Both ACL-free files belong to the same effective uid/gid.
            // Intersection cannot relax either the old or the current mode.
            let allowed = mode & after.map_or(0o777, |stamp| stamp.mode);
            file.set_permissions(fs::Permissions::from_mode(allowed))?;
            if permission_mode(&file.metadata()?) != allowed {
                return Err(unsafe_policy());
            }
        }
        #[cfg(not(unix))]
        {
            let mut permissions = file.metadata()?.permissions();
            permissions.set_readonly(mode != 0);
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        if security(&file)? != staging_security
            || single_link_id(&file)? != staged
            || !location.still_at(root, relative)
            || !stamp_matches(root, relative, after)
        {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if after.is_some() {
            fs::rename(&temporary, path)
        } else {
            // Publish only if nothing has recreated the name. On Windows a
            // read-only staging link cannot be removed after publication.
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStrExt;
                use windows::{core::PCWSTR, Win32::Storage::FileSystem::MoveFileW};
                let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
                let from = wide(&temporary);
                let to = wide(&path);
                // SAFETY: both buffers are NUL-terminated and live for the call.
                unsafe { MoveFileW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) }
                    .map_err(io::Error::other)
            }
            #[cfg(not(windows))]
            fs::hard_link(&temporary, path)
        }
    })();
    #[cfg(windows)]
    if result.is_err() {
        // Only change the staging file through the handle we created, never
        // a path that might now refer to a different file.
        let mut permissions = file.metadata()?.permissions();
        if permissions.readonly() {
            single_link_id(&file)?;
            permissions.set_readonly(false);
            file.set_permissions(permissions)?;
        }
    }
    drop(file);
    if result.is_err() || (cfg!(not(windows)) && after.is_none()) {
        fs::remove_file(temporary)?;
    }
    result
}

fn restore(
    db: &Db,
    home: &Path,
    engine: &str,
    session_id: &str,
    root: &Path,
    anchor: &SnapshotAnchor,
    approved: &[String],
) -> Result<UndoReport, String> {
    let _restore = RESTORE.lock();
    let Some(saved) = persistence::load(db, home, root, engine, session_id, anchor)? else {
        return Ok(UndoReport {
            conflicts: approved.to_vec(),
            ..UndoReport::default()
        });
    };
    let mut report = UndoReport::default();
    let mut saved = saved;
    let mut files = std::mem::take(&mut saved.files);
    for path in approved.iter().take(PATH_LIMIT) {
        let outcome = files
            .remove(path)
            .ok_or_else(|| "snapshot path missing".to_string())
            .and_then(|file| {
                let physical = &saved.targets[path];
                if !file.security_supported()
                    || !physical.still_at(root, path)
                    || other_writes(db, physical)
                    || !stamp_matches(root, path, file.after.as_ref())
                {
                    return Err("file changed".into());
                }
                let before = persistence::read_blob(home, &saved.blob_id, file.before)?;
                persistence::reserve(db, &saved, path)?;
                if !physical.still_at(root, path) {
                    return Err("parent changed".into());
                }
                restore_file(root, path, before, file.after.as_ref())
                    .map_err(|error| error.to_string())
            });
        if outcome.is_ok() {
            report.reverted.push(path.to_owned());
        } else {
            report.conflicts.push(path.to_owned());
        }
    }
    Ok(report)
}

#[tauri::command]
pub async fn preview_turn_files(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    workspace_path: String,
    anchor: SnapshotAnchor,
) -> Result<UndoPreview, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let root = local_workspace(&db, &workspace_path)?;
        preview(
            &db,
            &crate::paths::app_home(),
            &engine,
            &session_id,
            &root,
            &anchor,
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn restore_turn_files(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    workspace_path: String,
    anchor: SnapshotAnchor,
    approved_paths: Vec<String>,
) -> Result<UndoReport, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let root = local_workspace(&db, &workspace_path)?;
        restore(
            &db,
            &crate::paths::app_home(),
            &engine,
            &session_id,
            &root,
            &anchor,
            &approved_paths,
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests;
