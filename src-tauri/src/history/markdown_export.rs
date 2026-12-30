use super::reader::{self, CachedSession, SessionPage};
use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{oneshot, OnceCell};

const MAX_EXPORT_BYTES: usize = 32 * 1024 * 1024;
const EXPORT_LIFETIME: Duration = Duration::from_secs(15 * 60);
const MAX_PENDING_EXPORTS: usize = 8;

struct SelectedTarget {
    metadata: fs::Metadata,
    hash: String,
    #[cfg(windows)]
    identity: (u32, u32, u32),
    #[cfg(target_os = "macos")]
    acl: Option<String>,
}

#[cfg(windows)]
fn target_identity(path: &Path) -> Result<(u32, u32, u32), String> {
    let file = fs::File::open(path).map_err(|e| format!("Open export identity: {e}"))?;
    super::edit::windows_file_identity(&file).map_err(|e| format!("Inspect export identity: {e}"))
}

fn target_hash(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(|e| format!("Read export target: {e}"))?;
    let mut digest = Sha256::new();
    let mut bytes = [0u8; 64 * 1024];
    loop {
        let len = file.read(&mut bytes).map_err(|e| format!("Read export target: {e}"))?;
        if len == 0 { break; }
        digest.update(&bytes[..len]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn same_target(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != after.dev() || before.ino() != after.ino() { return false; }
        if before.uid() != after.uid() || before.gid() != after.gid()
            || before.mode() != after.mode() || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec() { return false; }
    }
    before.len() == after.len() && before.modified().ok() == after.modified().ok()
        && before.created().ok() == after.created().ok()
        && before.permissions().readonly() == after.permissions().readonly()
}

fn target_changed_error(path: &Path, error: String) -> String {
    if matches!(fs::symlink_metadata(path), Err(metadata_error) if metadata_error.kind() == io::ErrorKind::NotFound) {
        "The export target changed after selection; choose the destination again".to_string()
    } else {
        error
    }
}

fn export_target(path: &Path) -> Result<(PathBuf, Option<fs::Metadata>), String> {
    if !path.is_absolute()
        || path.components().any(|part| matches!(part, std::path::Component::ParentDir))
        || !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("txt"))
    {
        return Err("Choose an absolute .md or .txt file path".to_string());
    }
    let name = path.file_name().ok_or("Missing export filename")?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_) | Prefix::UNC(..) | Prefix::VerbatimUNC(..)))
        {
            return Err("Choose a drive or network path for the Markdown export".into());
        }
        // Canonicalized Win32 paths use the verbatim prefix, bypassing normal
        // DOS name checks. Reject devices and alternate streams before joining.
        let name = name.to_str().ok_or("Invalid export filename")?;
        let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        let numbered_device = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n));
        if numbered_device || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || name.chars().any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        {
            return Err("Choose a regular file with a valid Windows filename".into());
        }
    }
    let parent = path
        .parent()
        .ok_or("Missing export directory")?
        .canonicalize()
        .map_err(|error| format!("Resolve export directory: {error}"))?;
    let target = parent.join(name);
    let existing = match fs::symlink_metadata(&target) {
        Ok(meta) if !meta.is_file() || crate::paths::is_link_or_reparse_point(&meta) => {
            return Err("Choose a regular file for the Markdown export".to_string());
        }
        Ok(meta) => Some(meta),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("Inspect export file: {error}")),
    };
    Ok((target, existing))
}

#[cfg(windows)]
type DirectoryId = (u32, u32, u32);
#[cfg(unix)]
type DirectoryId = (u64, u64);

struct ExportDirectory {
    id: DirectoryId,
    #[cfg(windows)]
    _pin: fs::File,
}

// A new file has no identity yet. Bind its parent to the selection as well.
// Keep a Windows directory handle only during selection or publication, never
// for the duration of the potentially long history read.
fn export_directory(target: &Path) -> Result<ExportDirectory, String> {
    let parent = target.parent().ok_or("Missing export directory")?;
    #[cfg(windows)]
    let pin = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
            FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        fs::File::options()
            .access_mode((FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES).0)
            // CreateHardLinkW opens the destination directory for writing.
            // Deny delete sharing to prevent a rename while we publish.
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(parent).map_err(|e| format!("Pin export directory: {e}"))?
    };
    #[cfg(windows)]
    let metadata = pin.metadata();
    #[cfg(unix)]
    let metadata = fs::symlink_metadata(parent);
    let metadata = metadata.map_err(|e| format!("Inspect export directory: {e}"))?;
    if !metadata.is_dir() || crate::paths::is_link_or_reparse_point(&metadata) {
        return Err("The export directory changed after selection".into());
    }
    #[cfg(windows)]
    {
        let id = super::edit::windows_file_identity(&pin)
            .map_err(|e| format!("Inspect export directory identity: {e}"))?;
        Ok(ExportDirectory { id, _pin: pin })
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(ExportDirectory { id: (metadata.dev(), metadata.ino()) })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSource {
    workspace_path: String,
    engine: String,
    session_id: String,
    remote_path: Option<String>,
    expected_file_path: Option<String>,
}

struct PendingExport {
    target: PathBuf,
    directory_id: DirectoryId,
    selected: Option<SelectedTarget>,
    expires_at: Instant,
    remote: Option<ExportSource>,
    snapshot: OnceCell<Arc<CachedSession>>,
}

impl PendingExport {
    async fn snapshot_page(
        &self,
        before_seq: Option<i64>,
        load: impl Future<Output = Result<Arc<CachedSession>, String>>,
    ) -> Result<SessionPage, String> {
        let snapshot = self.snapshot.get_or_try_init(|| async {
            let snapshot = load.await?;
            if !reader::has_markdown_body(&snapshot) {
                return Err("export_incomplete".to_string());
            }
            Ok::<_,String>(snapshot)
        }).await?;
        Ok(reader::page_from_cached(snapshot, None, before_seq))
    }

    fn write(&self, content: &str) -> Result<(), String> {
        // A quick-export selection alone cannot authorize publication.
        // Dialog-only saves have no source and use their own loading route.
        if self.remote.is_some() && self.snapshot.get().is_none() {
            return Err("export_incomplete".into());
        }
        if content.len() > MAX_EXPORT_BYTES {
            return Err("Markdown export exceeds 32 MiB".to_string());
        }
        let (target, _) = export_target(&self.target)
            .map_err(|error| target_changed_error(&self.target, error))?;
        let directory = export_directory(&target)?;
        if target != self.target || directory.id != self.directory_id {
            return Err("The export directory changed after selection".to_string());
        }
        crate::settings::atomic_export_checked(&target, content,
            self.selected.as_ref().map(|selected| &selected.metadata), || {
                let (resolved, current) = export_target(&self.target)
                    .map_err(|error| target_changed_error(&self.target, error))?;
                if resolved != self.target || export_directory(&resolved)?.id != self.directory_id {
                    return Err("The export directory changed after selection".into());
                }
                match (&self.selected, current) {
                    (None, None) => Ok(()),
                    (Some(selected), Some(current)) if same_target(&selected.metadata, &current)
                        && target_hash(&self.target)? == selected.hash => {
                            #[cfg(windows)]
                            if target_identity(&self.target)? != selected.identity {
                                return Err("The export target changed after selection; choose the destination again".into());
                            }
                            #[cfg(target_os = "macos")]
                            if super::edit::macos_acl_snapshot_path(&self.target)
                                .map_err(|e| format!("Inspect export ACL: {e}"))? != selected.acl
                            {
                                return Err("The export target changed after selection; choose the destination again".into());
                            }
                            Ok(())
                        },
                    _ => Err("The export target changed after selection; choose the destination again".into()),
                }
            })
    }
}

#[derive(Default)]
pub struct MarkdownExports(Mutex<HashMap<String, Arc<PendingExport>>>);

fn missing_target() -> String {
    "Choose the destination for this export in the save dialog".to_string()
}

impl MarkdownExports {
    fn authorize(
        &self,
        selection: Option<PathBuf>,
        remote: Option<ExportSource>,
    ) -> Result<Option<String>, String> {
        let Some(path) = selection else {
            return Ok(None);
        };
        let (target, existing) = export_target(&path)?;
        let directory = export_directory(&target)?;
        let selected = existing.map(|metadata| -> Result<_, String> {
            #[cfg(windows)]
            let identity = target_identity(&target)?;
            #[cfg(target_os = "macos")]
            let acl = super::edit::macos_acl_snapshot_path(&target)
                .map_err(|e| format!("Inspect export ACL: {e}"))?;
            let hash = target_hash(&target)?;
            let (_, current) = export_target(&target)?;
            if !current.as_ref().is_some_and(|current| same_target(&metadata, current)) {
                return Err("The export target changed during selection".into());
            }
            #[cfg(windows)]
            if target_identity(&target)? != identity {
                return Err("The export target changed during selection".into());
            }
            #[cfg(target_os = "macos")]
            if super::edit::macos_acl_snapshot_path(&target)
                .map_err(|e| format!("Inspect export ACL: {e}"))? != acl
            {
                return Err("The export target changed during selection".into());
            }
            Ok(SelectedTarget {
                metadata,
                hash,
                #[cfg(windows)]
                identity,
                #[cfg(target_os = "macos")]
                acl,
            })
        }).transpose()?;
        let now = Instant::now();
        let mut pending = self.0.lock();
        pending.retain(|_, export| export.expires_at > now);
        if pending.len() >= MAX_PENDING_EXPORTS {
            return Err("Too many pending Markdown exports".to_string());
        }
        let token = uuid::Uuid::new_v4().to_string();
        pending.insert(
            token.clone(),
            Arc::new(PendingExport {
                target,
                directory_id: directory.id,
                selected,
                expires_at: now + EXPORT_LIFETIME,
                remote,
                snapshot: OnceCell::new(),
            }),
        );
        Ok(Some(token))
    }

    async fn page(
        &self,
        token: &str,
        before_seq: Option<i64>,
        load: impl Future<Output = Result<Arc<CachedSession>, String>>,
    ) -> Result<SessionPage, String> {
        let export = self.snapshot_export(token)?;
        let result = export.snapshot_page(before_seq, load).await;
        if result.is_err() {
            self.0.lock().remove(token);
        }
        result
    }

    fn snapshot_export(&self, token: &str) -> Result<Arc<PendingExport>, String> {
        self.0
            .lock()
            .get(token)
            .cloned()
            .filter(|export| export.expires_at > Instant::now())
            .ok_or_else(missing_target)
    }

    fn take(&self, token: &str) -> Result<Arc<PendingExport>, String> {
        self.0
            .lock()
            .remove(token)
            .filter(|export| export.expires_at > Instant::now())
            .ok_or_else(missing_target)
    }
}

#[tauri::command]
pub async fn begin_markdown_export(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    exports: tauri::State<'_, MarkdownExports>,
    title: String,
    filename: String,
    remote: Option<ExportSource>,
) -> Result<Option<String>, String> {
    let (send, receive) = oneshot::channel();
    let dialog = app
        .dialog()
        .file()
        .set_title(title)
        .set_file_name(filename)
        .add_filter("Markdown", &["md"]);
    #[cfg(desktop)]
    let dialog = dialog.set_parent(&window);
    #[cfg(not(desktop))]
    let _ = window;
    dialog.save_file(move |selection| {
        let _ = send.send(selection);
    });
    let selection = receive
        .await
        .map_err(|error| error.to_string())?
        .map(|path| path.into_path())
        .transpose()
        .map_err(|error| error.to_string())?;
    exports.authorize(selection, remote)
}

#[tauri::command]
pub async fn load_markdown_page(
    state: tauri::State<'_, crate::AppState>,
    exports: tauri::State<'_, MarkdownExports>,
    token: String,
    before_seq: Option<i64>,
) -> Result<SessionPage, String> {
    let export = exports.snapshot_export(&token)?;
    let source = export.remote.as_ref().ok_or("Missing export source")?;
    exports.page(&token, before_seq, async {
        if let Some(remote_path) = &source.remote_path {
            reader::remote_markdown_snapshot(&state.db, &source.workspace_path,
                &source.engine, &source.session_id, remote_path).await
        } else {
            let db = Arc::clone(&state.db);
            let engine = source.engine.clone();
            let session_id = source.session_id.clone();
            let workspace = source.workspace_path.clone();
            let expected = source.expected_file_path.clone();
            tauri::async_runtime::spawn_blocking(move ||
                reader::local_markdown_snapshot(&db, &engine, &session_id, &workspace, expected.as_deref())
            ).await.map_err(|e| e.to_string())?
        }
    }).await
}

#[tauri::command]
pub async fn export_markdown_file(
    exports: tauri::State<'_, MarkdownExports>,
    token: String,
    content: String,
) -> Result<(), String> {
    let export = exports.take(&token)?;
    tauri::async_runtime::spawn_blocking(move || export.write(&content))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn discard_markdown_export(exports: tauri::State<'_, MarkdownExports>, token: String) {
    exports.0.lock().remove(&token);
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest as _;
    use tauri::Manager;

    #[test]
    fn save_selection_never_overwrites_a_new_or_changed_target() {
        let scratch = crate::plugins::test_support::Scratch::new();
        for kind in ["new", "modified", "replaced", "deleted"] {
            let path = scratch.path(&format!("{kind}.md"));
            if kind != "new" { fs::write(&path, b"original\0bytes").unwrap(); }
            let exports = MarkdownExports::default();
            let token = exports.authorize(Some(path.clone()), None).unwrap().unwrap();
            match kind {
                "deleted" => fs::remove_file(&path).unwrap(),
                "replaced" => {
                    // Keep the old inode alive so a filesystem cannot recycle
                    // it for a same-byte replacement on this fast test.
                    fs::rename(&path, scratch.path("old-target.md")).unwrap();
                    fs::write(&path, b"original\0bytes").unwrap();
                }
                _ => fs::write(&path, b"keep these new bytes\0\xff").unwrap(),
            }
            let before = fs::read(&path).ok();
            assert!(exports.take(&token).unwrap().write("export").unwrap_err().contains("changed after selection"));
            assert_eq!(fs::read(&path).ok(), before);
        }
    }

    #[test]
    #[cfg(windows)]
    fn export_directory_pin_prevents_renames_only_during_publication() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let parent = scratch.path("selected");
        let moved = scratch.path("moved");
        fs::create_dir(&parent).unwrap();
        let pin = export_directory(&parent.join("report.md")).unwrap();
        assert!(fs::rename(&parent, &moved).is_err());
        drop(pin);
        fs::rename(&parent, &moved).unwrap();
    }

    #[test]
    fn new_destination_rejects_a_replaced_parent_or_redirected_directory() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let other = scratch.path("other");
        fs::create_dir(&other).unwrap();
        for kind in ["redirect", "replace"] {
            let parent = scratch.path(kind);
            fs::create_dir(&parent).unwrap();
            let exports = MarkdownExports::default();
            let token = exports.authorize(Some(parent.join("new.md")), None).unwrap().unwrap();
            fs::rename(&parent, scratch.path(&format!("original-{kind}"))).unwrap();
            if kind == "redirect" {
                assert!(crate::plugins::test_support::create_dir_link(&parent, &other));
            } else {
                fs::create_dir(&parent).unwrap();
            }
            let result = exports.take(&token).unwrap().write("report");
            assert!(result.is_err(), "published to {kind} directory");
            assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
        }
    }

    #[test]
    fn unresolved_recovery_blocks_replacement_even_when_the_write_token_is_consumed() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("report.md");
        let digest = sha2::Sha256::digest(b"report.md");
        let suffix = digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let record = scratch.path(&format!(".ccgui-export-recovery-{suffix}.json"));
        let original = b"original export\0\xff";
        let recovery = b"previous unresolved recovery metadata";
        fs::write(&target, original).unwrap();
        fs::write(&record, recovery).unwrap();
        let exports = MarkdownExports::default();
        let token = exports.authorize(Some(target.clone()), None).unwrap().unwrap();
        let error = exports.take(&token).unwrap().write("replacement").unwrap_err();
        assert!(error.contains(&record.display().to_string()));
        assert!(exports.take(&token).is_err());
        assert_eq!(fs::read(&target).unwrap(), original);
        assert_eq!(fs::read(&record).unwrap(), recovery);
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 2);
    }

    #[test]
    fn new_target_publication_is_exclusive_even_after_final_check() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("race.md");
        let result = crate::settings::atomic_export_checked(&target, "export", None, || {
            fs::write(&target, "racing creator").unwrap();
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "racing creator");
    }

    #[test]
    fn replacing_an_existing_target_after_final_check_preserves_competing_bytes() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("existing-race.md");
        let displaced = scratch.path("selected-original.md");
        let original = b"selected destination";
        let competitor = b"competing writer bytes\0\xff";
        fs::write(&target, original).unwrap();
        let selected = fs::metadata(&target).unwrap();
        let result = crate::settings::atomic_export_checked(&target, "export", Some(&selected), || {
            assert_eq!(fs::read(&target).unwrap(), original, "final selection check passed");
            fs::rename(&target, &displaced).unwrap();
            fs::write(&target, competitor).unwrap();
            Ok(())
        });
        assert!(result.unwrap_err().contains("changed after selection"));
        assert_eq!(fs::read(&target).unwrap(), competitor);
    }

    #[tokio::test]
    async fn opencode_export_read_failure_preserves_destination_bytes() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("existing.md");
        let original = b"existing destination\0\xff\xfe";
        fs::write(&target, original).unwrap();
        let exports = MarkdownExports::default();
        let token = exports.authorize(Some(target.clone()), None).unwrap().unwrap();
        let export = exports.snapshot_export(&token).unwrap();
        let broken = scratch.path("opencode.db");
        let native = rusqlite::Connection::open(&broken).unwrap();
        native.execute_batch("CREATE TABLE session(id TEXT PRIMARY KEY); INSERT INTO session VALUES('ses_read');
            CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL);
            CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL);
            INSERT INTO message VALUES('msg_read','ses_read',1,'{\"role\":\"assistant\"}');").unwrap();
        native.execute("INSERT INTO part VALUES('prt_read','msg_read',1,?1)", [r#"{"type":"text"}"#]).unwrap();
        drop(native);
        let registry = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
        registry.0.lock().execute("INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms)
            VALUES('opencode','ses_read',?1,?2,0,0)", rusqlite::params![scratch.0.to_string_lossy(), crate::history::opencode_db_session_path(&broken, "ses_read").to_string_lossy()]).unwrap();
        let result = export.snapshot_page(None, async {
            reader::local_markdown_snapshot(&registry, "opencode", "ses_read", &scratch.0.to_string_lossy(), None)
        }).await;
        assert!(result.err().unwrap().contains("text part requires a string"));
        let native = rusqlite::Connection::open(&broken).unwrap();
        native.execute("UPDATE part SET data=?1 WHERE id='prt_read'", [r#"{"type":"text","text":123}"#]).unwrap();
        drop(native);
        let result = export.snapshot_page(None, async {
            reader::local_markdown_snapshot(&registry, "opencode", "ses_read", &scratch.0.to_string_lossy(), None)
        }).await;
        assert!(result.err().unwrap().contains("text part requires a string"));
        assert!(export.snapshot.get().is_none());
        assert_eq!(fs::read(&target).unwrap(), original);
    }

    #[tokio::test]
    async fn corrupted_claude_transcript_with_no_messages_preserves_destination_bytes() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("corrupt-full.md");
        let original = b"old export\0bytes\xff";
        fs::write(&target, original).unwrap();
        let exports = MarkdownExports::default();
        let token = exports.authorize(Some(target.clone()), None).unwrap().unwrap();
        let export = exports.snapshot_export(&token).unwrap();
        let result = export.snapshot_page(None, async {
            reader::markdown_snapshot_from_bytes(
                "claude",
                &Default::default(),
                br#"{\"type\":\"assistant\",\"message\":{"#,
            )
        }).await;
        assert!(result.is_err_and(|error| error.contains("incomplete Claude transcript")));
        assert_eq!(fs::read(&target).unwrap(), original);
    }

    #[tokio::test]
    async fn pi_and_omp_corrupted_transcripts_preserve_destination_bytes() {
        let user = r#"{"type":"message","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":[{"type":"text","text":"hello"}]}}"#;
        let partial = r#"{"type":"message","timestamp":"2026-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"truncated"}]"#;
        for engine in ["pi", "omp"] {
            for (kind, transcript) in [("whole", partial.to_string()), ("partial", format!("{user}\n{partial}"))] {
                let scratch = crate::plugins::test_support::Scratch::new();
                let target = scratch.path(&format!("{engine}-{kind}.md"));
                let original = b"previous complete export\0\xfe";
                fs::write(&target, original).unwrap();
                let exports = MarkdownExports::default();
                let token = exports.authorize(Some(target.clone()), None).unwrap().unwrap();
                let export = exports.snapshot_export(&token).unwrap();
                let result = export.snapshot_page(None, async {
                    reader::markdown_snapshot_from_bytes(
                        engine,
                        &Default::default(),
                        transcript.as_bytes(),
                    )
                }).await;
                assert!(result.is_err_and(|error| error.contains(&format!("incomplete {engine} transcript"))));
                assert_eq!(fs::read(&target).unwrap(), original);
            }
        }
    }

    #[tokio::test]
    async fn partially_corrupted_claude_transcript_preserves_destination_bytes() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("corrupt-partial.md");
        let original = b"previous complete export\0\xfe";
        fs::write(&target, original).unwrap();
        let exports = MarkdownExports::default();
        let token = exports.authorize(Some(target.clone()), None).unwrap().unwrap();
        let export = exports.snapshot_export(&token).unwrap();
        let transcript = concat!(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"keep this"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"truncated"}]"#
        );
        let result = export.snapshot_page(None, async {
            reader::markdown_snapshot_from_bytes(
                "claude",
                &Default::default(),
                transcript.as_bytes(),
            )
        }).await;
        assert!(result.is_err_and(|error| error.contains("incomplete Claude transcript")));
        assert_eq!(fs::read(&target).unwrap(), original);
    }

    #[test]
    fn an_open_dialog_grant_cannot_authorize_an_export() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("报告 [2].md");
        let opened = scratch.path("opened.md");
        fs::write(&opened, "already here").unwrap();
        let scope = app.asset_protocol_scope();
        scope.allow_file(&opened).unwrap();
        assert!(scope.is_allowed(&opened));
        let exports = MarkdownExports::default();
        assert!(exports.take(opened.to_str().unwrap()).is_err());
        let token = exports
            .authorize(Some(target.clone()), None)
            .unwrap()
            .unwrap();
        let content = "# 中文 😀\n\n한국어\n";
        exports.take(&token).unwrap().write(content).unwrap();
        assert_eq!(fs::read(&target).unwrap(), content.as_bytes());
        assert_eq!(fs::read_to_string(opened).unwrap(), "already here");
        assert!(exports.take(&token).is_err());
    }

    #[test]
    fn cancelling_save_never_touches_the_suggested_file() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let path = scratch.path("suggested.md");
        fs::write(&path, "existing").unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();

        let exports = MarkdownExports::default();
        assert_eq!(exports.authorize(None, None).unwrap(), None);
        assert!(exports.0.lock().is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "existing");
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    }

    #[test]
    fn markdown_export_rejects_traversal_and_windows_devices() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let child = scratch.path("child");
        fs::create_dir(&child).unwrap();
        assert!(export_target(&child.join("../report.md")).is_err());
        #[cfg(windows)]
        for name in ["CON.md", "con .abc.md", "Nul.txt", "LPT².md", "CoM1.notes.md",
                     "bad*.md", "a.md:stream.md", "CONOUT$.txt", "com¹ .md", "a:stream.txt",
                     "nul .part.md", "Lpt9.notes.txt", "conin$.md"] {
            assert!(export_target(&scratch.path(name)).is_err(), "{name}");
        }
    }

    #[test]
    fn validates_extension_path_type_and_size() {
        let scratch = crate::plugins::test_support::Scratch::new();
        assert!(export_target(&scratch.path("a.MD")).is_ok());
        assert!(export_target(&scratch.path("a.txt")).is_ok());
        assert!(export_target(Path::new("relative.md")).is_err());
        assert!(export_target(&scratch.path("a.json")).is_err());
        let path = scratch.path("a.md");
        let exports = MarkdownExports::default();
        let token = exports
            .authorize(Some(path.clone()), None)
            .unwrap()
            .unwrap();
        assert!(exports
            .take(&token)
            .unwrap()
            .write(&"x".repeat(MAX_EXPORT_BYTES + 1))
            .is_err());
        assert!(!path.exists());
        #[cfg(windows)]
        assert!(export_target(&scratch.path("a.md:stream.md")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn changing_mode_after_final_check_preserves_the_competing_mode() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("mode-race.md");
        fs::write(&target, "original").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let selected = fs::metadata(&target).unwrap();
        let result = crate::settings::atomic_export_checked(&target, "export", Some(&selected), || {
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
            Ok(())
        });
        assert!(result.unwrap_err().contains("changed after selection"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o7777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn replacing_an_export_preserves_its_mode_and_new_exports_are_private() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let scratch = crate::plugins::test_support::Scratch::new();
        let existing = scratch.path("existing.md");
        fs::write(&existing, "old").unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o640)).unwrap();
        let default_gid = fs::metadata(&existing).unwrap().gid();
        let alternate = rustix::process::getgroups().unwrap().into_iter()
            .find(|gid| gid.as_raw() != default_gid);
        if let Some(gid) = alternate {
            std::os::unix::fs::chown(&existing, None, Some(gid.as_raw())).unwrap();
        }
        let original = fs::metadata(&existing).unwrap();
        let exports = MarkdownExports::default();
        for (path, mode) in [(existing, 0o640), (scratch.path("new.md"), 0o600)] {
            let token = exports
                .authorize(Some(path.clone()), None)
                .unwrap()
                .unwrap();
            exports.take(&token).unwrap().write("updated").unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), "updated");
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
                mode
            );
            if mode == 0o640 {
                let updated = fs::metadata(&path).unwrap();
                assert_eq!(updated.uid(), original.uid());
                assert_eq!(updated.gid(), original.gid());
            }
        }
    }

    #[tokio::test]
    async fn local_export_reads_one_fresh_snapshot_and_keeps_all_pages_stable() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let transcript = scratch.path("session.jsonl");
        let lines = (0..215).map(|i| serde_json::json!({
            "type":"assistant", "message":{"role":"assistant", "content":[{"type":"text", "text":format!("turn {i}")}]}
        }).to_string()).collect::<Vec<_>>().join("\n");
        fs::write(&transcript, lines).unwrap();
        // A single OnceCell owns this immutable local parse even if live history
        // is refreshed between pages. The reader test covers stale OpenCode parts.
        let exports = MarkdownExports::default();
        let token = exports.authorize(Some(scratch.path("local.md")), None).unwrap().unwrap();
        let export = exports.snapshot_export(&token).unwrap();
        let reads = std::cell::Cell::new(0);
        let mut before = None;
        let mut pages = Vec::new();
        loop {
            let page = export.snapshot_page(before, async {
                reads.set(reads.get() + 1);
                reader::markdown_snapshot_from_bytes("claude", &Default::default(), &fs::read(&transcript).unwrap())
            }).await.unwrap();
            fs::write(&transcript, "changed after first page").unwrap();
            pages.push(page.messages.into_iter().map(|m| m.text).collect::<Vec<_>>());
            before = page.next_before;
            if before.is_none() { break; }
        }
        assert_eq!(reads.get(), 1);
        assert_eq!(pages.len(), 3);
        assert_eq!(pages.into_iter().rev().flatten().collect::<Vec<_>>(), (0..215).map(|i| format!("turn {i}")).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn remote_export_transfers_once_and_pages_the_same_snapshot_in_order() {
        use std::cell::Cell;
        let scratch = crate::plugins::test_support::Scratch::new();
        let exports = MarkdownExports::default();
        let token = exports
            .authorize(Some(scratch.path("remote.md")), None)
            .unwrap()
            .unwrap();
        let export = exports.snapshot_export(&token).unwrap();
        let expected: Vec<_> = (0..215).map(|i| format!("turn {i}")).collect();
        let transcript = expected.iter().enumerate().map(|(i, text)| {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            serde_json::json!({"type": role, "message": {"role": role, "content": [{"type":"text", "text":text}]}}).to_string()
        }).collect::<Vec<_>>().join("\n");
        let transfers = Cell::new(0);
        let mut pages = Vec::new();
        let mut before = None;
        loop {
            let page = export
                .snapshot_page(before, async {
                    transfers.set(transfers.get() + 1);
                    reader::markdown_snapshot_from_bytes(
                        "claude",
                        &Default::default(),
                        transcript.as_bytes(),
                    )
                })
                .await
                .unwrap();
            pages.push(
                page.messages
                    .into_iter()
                    .map(|message| message.text)
                    .collect::<Vec<_>>(),
            );
            before = page.next_before;
            if before.is_none() {
                break;
            }
        }
        assert_eq!(transfers.get(), 1);
        assert_eq!(pages.len(), 3);
        assert_eq!(
            pages.into_iter().rev().flatten().collect::<Vec<_>>(),
            expected
        );
    }

    fn source(engine: &str) -> ExportSource {
        ExportSource {
            engine: engine.to_owned(),
            workspace_path: "/ws".into(),
            session_id: "A".into(),
            remote_path: None,
            expected_file_path: None,
        }
    }

    #[tokio::test]
    async fn invalid_quick_snapshots_revoke_selection_and_preserve_the_report() {
        let scratch = crate::history::fixtures::Scratch::new();
        let db = scratch.db();
        let exports = MarkdownExports::default();
        let target = scratch.path("report.md");
        let old = b"previous report\0\xfe";
        fs::write(&target, old).unwrap();
        let good = r#"{"type":"session_meta","payload":{"id":"A"}}"#;
        let other = r#"{"type":"session_meta","payload":{"id":"B"}}"#;
        let user = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}"#;
        let tool = r#"{"type":"response_item","payload":{"type":"function_call","name":"read","call_id":"t","arguments":"{}"}}"#;
        let malformed = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":null}]}}"#;
        for compressed in [false, true] {
            let file = scratch.path(if compressed { "a.jsonl.zst" } else { "a.jsonl" });
            let replace = |text: &str| {
                let data = if compressed {
                    zstd::encode_all(text.as_bytes(), 1).unwrap()
                } else {
                    text.as_bytes().to_vec()
                };
                fs::write(&file, data).unwrap();
            };
            replace(&format!("{good}\n{user}"));
            db.0.lock().execute("INSERT OR REPLACE INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms)
                VALUES('codex','A','/ws',?1,0,0)", [file.to_string_lossy().as_ref()]).unwrap();
            for data in [
                format!("{other}\n{user}"),
                format!("{good}\n{user}\n{other}"),
                format!("{good}\n{user}\n{malformed}"),
                format!("{good}\n{tool}"),
                good.into(),
            ] {
                let token = exports
                    .authorize(Some(target.clone()), Some(source("codex")))
                    .unwrap()
                    .unwrap();
                let pending = exports.snapshot_export(&token).unwrap();
                assert!(pending.write("premature").is_err());
                replace(&data);
                let result = exports
                    .page(&token, None, async {
                        reader::local_markdown_snapshot(&db, "codex", "A", "/ws", None)
                    })
                    .await;
                assert!(result.is_err());
                assert!(exports.take(&token).is_err());
                assert!(pending.write("invalid").is_err());
                assert_eq!(fs::read(&target).unwrap(), old);
                replace(&format!("{good}\n{user}"));
            }
        }
    }

    #[tokio::test]
    async fn count_only_quick_pages_never_populate_the_image_store_even_on_save_or_cancel() {
        use serde_json::json;
        let scratch = crate::history::fixtures::Scratch::new();
        let cache = scratch.path("session-images");
        fs::create_dir(&cache).unwrap();
        fs::write(cache.join("existing"), b"old").unwrap();
        let _cache = crate::history::images::test_store_root(&cache);
        let check_cache = || {
            assert_eq!(fs::read_dir(&cache).unwrap().count(), 1);
            assert_eq!(fs::read(cache.join("existing")).unwrap(), b"old");
        };
        let exports = MarkdownExports::default();
        let target = scratch.path("images.md");
        let grok = |body: &str| json!({"type":"user","content":[{"type":"text","text":body}]});
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGk="}});
        let claude =
            |content: serde_json::Value| json!({"type":"user","message":{"content":content}});
        for (engine, record, text, count) in [
            ("grok", grok("<image_files>\n1. /tmp/one.png\n</image_files>\n\n<user_query>look</user_query>"), "look", 1),
            ("grok", grok("<image_files>\n1. /tmp/one.png\n</image_files>\n\n<user_query></user_query>"), "", 1),
            ("grok", json!({"type":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,aGk="}}]}), "", 1),
            ("omp", json!({"type":"message","message":{"role":"user","content":[{"type":"image","data":format!("blob:sha256:{}", "a".repeat(64))}]}}), "", 1),
            ("claude", claude(json!([image])), "", 1),
            ("claude", claude(json!([image, image, {"type":"text","text":"two"}])), "two", 2),
            ("claude", claude(json!("plain")), "plain", 0),
            ("claude", json!({"type":"assistant","message":{"content":[image]}}), "", 1),
        ] {
            for cancel in [true, false] {
                fs::write(&target, "old").unwrap();
                let token = exports.authorize(Some(target.clone()), Some(source(engine))).unwrap().unwrap();
                check_cache();
                let page = exports.page(&token, None, async {
                    reader::markdown_snapshot_from_bytes(engine, &Default::default(), record.to_string().as_bytes())
                }).await.unwrap();
                assert_eq!(page.messages.len(), 1);
                let row = &page.messages[0];
                assert_eq!(row.text, text);
                assert_eq!(row.image_count.unwrap_or(0), count);
                let wire = serde_json::to_value(row).unwrap();
                assert!(wire.get("images").is_none());
                if count > 0 { assert_eq!(wire["imageCount"], count); }
                for hidden in ["aGk=", "/tmp/", "blob:", "ccgui-image:"] {
                    assert!(!wire.to_string().contains(hidden));
                }
                check_cache();
                if cancel {
                    exports.0.lock().remove(&token);
                    assert_eq!(fs::read(&target).unwrap(), b"old");
                } else {
                    let content = format!("{}\nImages: {}", row.text, row.image_count.unwrap_or(0));
                    exports.take(&token).unwrap().write(&content).unwrap();
                    assert_eq!(fs::read_to_string(&target).unwrap(), format!("{text}\nImages: {count}"));
                }
                assert!(exports.take(&token).is_err());
                check_cache();
            }
        }
    }

    #[tokio::test]
    async fn jsonl_and_agy_visible_fields_round_trip_through_pages_and_saved_bytes() {
        let scratch = crate::history::fixtures::Scratch::new();
        let _home = crate::history::fixtures::HomeGuard::set_var("ANTIGRAVITY_HOME", &scratch.0);
        let db = scratch.db();
        let exports = MarkdownExports::default();
        let prompt = "    code\r\n\r\n~~~~md\r\n\r\n[CCGUI internal request-tail]\r\nexample\r\n~~~~\r\nAfter\r\n\r\n";
        let replies = [
            "Waiting for a reply",
            r#"{"toolAction":"example","sessionID":"literal"}"#,
            "✅",
        ];
        let wrap = |field: u8, body: &[u8]| {
            let mut out = vec![(field << 3) | 2, u8::try_from(body.len()).unwrap()];
            out.extend_from_slice(body);
            out
        };
        for engine in ["claude", "agy"] {
            let path = scratch.path(if engine == "agy" {
                "A.db"
            } else {
                "turns.jsonl"
            });
            let expected = [prompt, replies[0], replies[1], replies[2]];
            if engine == "agy" {
                let native = rusqlite::Connection::open(&path).unwrap();
                native
                    .execute_batch(
                        "CREATE TABLE steps(idx INTEGER, step_type INTEGER, step_payload BLOB)",
                    )
                    .unwrap();
                for (i, text) in expected.iter().enumerate() {
                    let (kind, field) = if i == 0 { (14, 2) } else { (15, 1) };
                    let mut body = wrap(field, text.as_bytes());
                    body.extend(wrap(3, b"hidden reasoning"));
                    body.extend(wrap(5, &wrap(1, b"nested tool")));
                    let mut step = vec![0xa2, 1];
                    if body.len() >= 128 {
                        step.extend([body.len() as u8 | 128, 1]);
                    } else {
                        step.push(body.len() as u8);
                    };
                    step.extend(body);
                    native
                        .execute(
                            "INSERT INTO steps VALUES(?1,?2,?3)",
                            rusqlite::params![i as i64, kind, step],
                        )
                        .unwrap();
                }
            } else {
                let rows = expected.iter().enumerate().map(|(i, text)| {
                    let role = if i == 0 { "user" } else { "assistant" };
                    serde_json::json!({"type":role,"message":{"role":role,"content":[{"type":"text","text":text}]}}).to_string()
                }).collect::<Vec<_>>();
                fs::write(&path, rows.join("\n")).unwrap();
            }
            db.0.lock().execute("INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms)
                VALUES(?1,'A','/ws',?2,0,0)", rusqlite::params![engine,path.to_string_lossy()]).unwrap();
            let browse =
                crate::history::parse_session_file(engine, &path, &Default::default()).unwrap();
            assert_eq!(
                browse
                    .messages
                    .iter()
                    .map(|row| row.text.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
            let file = scratch.path(&format!("{engine}.md"));
            let token = exports
                .authorize(Some(file.clone()), Some(source(engine)))
                .unwrap()
                .unwrap();
            let page = exports
                .page(&token, None, async {
                    reader::local_markdown_snapshot(&db, engine, "A", "/ws", None)
                })
                .await
                .unwrap();
            let body = page
                .messages
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            exports.take(&token).unwrap().write(&body).unwrap();
            assert_eq!(fs::read(&file).unwrap(), expected.join("\n\n").as_bytes());
        }
    }

    #[tokio::test]
    async fn verified_badge_survives_reopen_and_quick_export_without_the_private_frame() {
        let scratch = crate::history::fixtures::Scratch::new();
        let db = scratch.db();
        let id = "e2bc8148-cdac-4828-a9a5-2f2f1280fd0c";
        let frame = format!("\n\n<!-- ccgui:agent-start:{id} -->\n## Agent Role and Instructions\n\nAgent Name: Bot\n\nAgent Icon: 🦆\n\nBot Id: bird\n\nprivate instructions");
        let prompt = format!(
            "Question{frame}\n<!-- ccgui:agent-end:{id}:{} -->",
            frame.encode_utf16().count()
        );
        let record = serde_json::json!({"type":"response_item","payload":{
            "type":"message","role":"user","content":[
                {"type":"input_text","text":"<environment_context>workspace</environment_context>"},
                {"type":"input_text","text":prompt}
            ]
        }});
        let path = scratch.path("agent.jsonl");
        fs::write(&path, record.to_string()).unwrap();
        db.0.lock().execute("INSERT INTO sessions(engine,session_id,workspace_path,file_path,file_size,file_mtime_ms)
            VALUES('codex','A','/ws',?1,0,0)", [path.to_string_lossy().as_ref()]).unwrap();
        let identity = format!("agent:{}", crate::history::agent_prompt_hash(&prompt));
        db.record_accepted_internal_frame_hash("codex", "A", &identity, "/ws")
            .unwrap();
        let browse =
            reader::load_session_page_blocking(&db, "codex", "A", None, None, true).unwrap();
        let exports = MarkdownExports::default();
        let target = scratch.path("agent.md");
        let token = exports
            .authorize(Some(target.clone()), Some(source("codex")))
            .unwrap()
            .unwrap();
        let page = exports
            .page(&token, None, async {
                reader::local_markdown_snapshot(&db, "codex", "A", "/ws", None)
            })
            .await
            .unwrap();
        for rows in [&browse.messages, &page.messages] {
            let wire = serde_json::to_value(rows).unwrap();
            assert_eq!(
                wire[0]["agentBadge"],
                serde_json::json!({"name":"Bot","icon":"🦆","botId":"bird"})
            );
            assert_eq!(wire[0]["text"], "Question");
            assert!(!wire.to_string().contains("private"));
            assert!(!wire.to_string().contains("agent-start"));
        }
        exports
            .take(&token)
            .unwrap()
            .write(&page.messages[0].text)
            .unwrap();
        assert_eq!(fs::read(target).unwrap(), b"Question");
    }
}
