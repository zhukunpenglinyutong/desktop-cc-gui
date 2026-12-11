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

fn export_target(path: &Path) -> Result<(PathBuf, Option<fs::Metadata>), String> {
    if !path.is_absolute()
        || !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("txt"))
    {
        return Err("Choose an absolute .md or .txt file path".to_string());
    }
    let name = path.file_name().ok_or("Missing export filename")?;
    #[cfg(windows)]
    if name.to_string_lossy().contains(':') {
        return Err("Choose a regular file, not an alternate data stream".to_string());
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSource {
    workspace_path: String,
    engine: String,
    session_id: String,
    remote_path: Option<String>,
}

struct PendingExport {
    target: PathBuf,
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
        let snapshot = self.snapshot.get_or_try_init(|| load).await?;
        Ok(reader::page_from_cached(snapshot, None, before_seq))
    }

    fn write(&self, content: &str) -> Result<(), String> {
        if content.len() > MAX_EXPORT_BYTES {
            return Err("Markdown export exceeds 32 MiB".to_string());
        }
        let (target, existing) = export_target(&self.target)?;
        if target != self.target {
            return Err("The export directory changed after selection".to_string());
        }
        crate::settings::atomic_replace_preserving_mode(&target, content, existing.as_ref())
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
        let (target, _) = export_target(&path)?;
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
                expires_at: now + EXPORT_LIFETIME,
                remote,
                snapshot: OnceCell::new(),
            }),
        );
        Ok(Some(token))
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
    export.snapshot_page(before_seq, async {
        if let Some(remote_path) = &source.remote_path {
            reader::remote_markdown_snapshot(&state.db, &source.workspace_path,
                &source.engine, &source.session_id, remote_path).await
        } else {
            let db = Arc::clone(&state.db);
            let engine = source.engine.clone();
            let session_id = source.session_id.clone();
            tauri::async_runtime::spawn_blocking(move ||
                reader::local_markdown_snapshot(&db, &engine, &session_id)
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
    use tauri::Manager;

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
                reader::markdown_snapshot_from_bytes(&scratch.0, "claude", &Default::default(), &fs::read(&transcript).unwrap())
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
                        &scratch.0,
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
}
