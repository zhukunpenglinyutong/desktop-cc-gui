//! Settings commands and serialized read/modify/write operations.
mod atomic;
mod legacy_groups;
mod model;
mod pairing;
mod paths;

pub(crate) use atomic::{
    atomic_replace, atomic_write, atomic_write_document, atomic_write_document_with,
    publish_staged,
};
pub use legacy_groups::import_legacy_groups_once;
use model::normalize_pet_settings;
pub use model::{AppSettings, PetPosition, WorkspaceGroup};
pub use pairing::{consume_web_auth_key, generate_pair_key, rotate_web_auth_key};
pub(crate) use paths::{apply_codex_home, validate_bin_override};
use std::collections::HashMap;
use tauri::Emitter;

/// Older clients preserved arbitrary extra keys. None of these fields proves
/// desktop consent, and forwarding them could re-enable them on downgrade.
pub(crate) fn discard_legacy_extension_settings(settings: &mut AppSettings) {
    for key in [
        "piWorkspaceExtensions",
        "piApprovedWorkspacePaths",
        "ompWorkspaceExtensions",
    ] {
        settings.bin_overrides.remove(key);
    }
}

pub fn read_settings() -> Result<AppSettings, String> {
    let path = crate::paths::settings_path();
    if !path.exists() {
        return Ok(AppSettings::default());
    }
    let content =
        std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if content.trim().is_empty() {
        return Ok(AppSettings::default());
    }
    let mut settings: AppSettings =
        serde_json::from_str(&content).map_err(|e| format!("parse {}: {e}", path.display()))?;
    normalize_pet_settings(&mut settings);
    discard_legacy_extension_settings(&mut settings);
    Ok(settings)
}

#[tauri::command]
pub fn get_app_settings() -> Result<AppSettings, String> {
    read_settings()
}

/// The pairing code can rotate between reading preferences and saving them.
/// A whole-window snapshot has no authority over pairing or the relay.
fn preserve_dedicated_fields(incoming: &mut AppSettings, current: &AppSettings) {
    incoming.prompt_suggestions = current.prompt_suggestions;
    incoming.web_auth_enabled = current.web_auth_enabled;
    incoming.web_auth_key.clone_from(&current.web_auth_key);
    incoming.web_relay_url.clone_from(&current.web_relay_url);
    incoming.web_relay_key.clone_from(&current.web_relay_key);
    incoming.web_relay_unattended = current.web_relay_unattended;
    incoming
        .workspace_default_engines
        .clone_from(&current.workspace_default_engines);
    if incoming.analytics_enabled.is_none() {
        incoming.analytics_enabled = current.analytics_enabled;
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AccessEdit {
    Pairing,
    RelayTarget,
}

impl AccessEdit {
    fn apply(self, current: &mut AppSettings, incoming: AppSettings) {
        match self {
            Self::Pairing => {
                if current.web_auth_enabled != incoming.web_auth_enabled {
                    current.web_auth_enabled = incoming.web_auth_enabled;
                    // The writer mints a fresh code on enable. Never import a client code.
                    current.web_auth_key = None;
                }
            }
            Self::RelayTarget => {
                current.web_relay_url = incoming.web_relay_url;
                current.web_relay_key = incoming.web_relay_key;
            }
        }
    }
}

pub fn update_app_settings<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    settings: AppSettings,
) -> Result<(), String> {
    update_app_settings_merged(app, settings, None)
}

pub(crate) mod ipc {
    use super::*;

    #[tauri::command]
    pub(crate) fn update_app_settings<R: tauri::Runtime>(
        app: tauri::AppHandle<R>,
        settings: AppSettings,
        access_edit: Option<AccessEdit>,
    ) -> Result<(), String> {
        // Only the desktop command accepts a scoped access edit. The web bridge
        // calls update_app_settings_merged directly and ignores this argument.
        if let Some(edit) = access_edit {
            let warning = {
                let _guard = settings_write_lock();
                let mut current = read_settings()?;
                edit.apply(&mut current, settings);
                persist_settings_committed(&mut current)?
            };
            let _ = app.emit("settings://changed", ());
            return warning.map_or(Ok(()), Err);
        }
        super::update_app_settings(app, settings)
    }
}

#[tauri::command]
pub fn set_workspace_default_engine<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    workspace_id: String,
    engine: String,
) -> Result<HashMap<String, String>, String> {
    let engines = {
        let _guard = settings_write_lock();
        let mut settings = read_settings()?;
        if engine.is_empty() {
            settings.workspace_default_engines.remove(&workspace_id);
        } else {
            settings
                .workspace_default_engines
                .insert(workspace_id, engine);
        }
        let content = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
        atomic_write(&crate::paths::settings_path(), &content)?;
        settings.workspace_default_engines
    };
    let _ = app.emit("settings://changed", ());
    Ok(engines)
}

/// Prepare a full-object write against the stored snapshot. Read failures are
/// authoritative for every surface: a corrupt settings file must never let a
/// stale full object re-enable command-owned fields such as predictions.
fn merge_full_settings_for_write(
    mut settings: AppSettings,
    current: Result<AppSettings, String>,
    remote_merge: Option<fn(AppSettings, &AppSettings) -> AppSettings>,
) -> Result<(AppSettings, Option<String>), String> {
    let current = current
        .as_ref()
        .map_err(|e| format!("read settings: {e}"))?;
    if let Some(merge) = remote_merge {
        settings = merge(settings, current);
    }
    // Reject a changed, invalid Codex executable before committing the full
    // snapshot. Unchanged stale overrides still go through normal migration.
    if let Some(bin) = settings
        .bin_override("codex")
        .filter(|s| !s.trim().is_empty())
    {
        if Some(bin) != current.bin_override("codex") {
            validate_bin_override(bin)?;
        }
    }
    preserve_dedicated_fields(&mut settings, current);
    Ok((settings, current.codex_home.clone()))
}

/// Full-object settings write. Reading the stored copy, merging fields the
/// incoming object must not reset, and persisting all happen under the one
/// settings write lock: read-then-lock let a concurrent dedicated write
/// (`analytics_enabled_set`, the web-access toggles) be overwritten by the
/// stale copy. `remote_merge` (web bridge) keeps desktop-owned fields and
/// fails closed when the stored copy cannot be read.
pub(crate) fn update_app_settings_merged<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    mut settings: AppSettings,
    remote_merge: Option<fn(AppSettings, &AppSettings) -> AppSettings>,
) -> Result<(), String> {
    let (prev_home, result) = {
        let _guard = settings_write_lock();
        let (merged, prev_home) =
            merge_full_settings_for_write(settings, read_settings(), remote_merge)?;
        settings = merged;
        let committed = persist_settings_committed(&mut settings);
        // 写盘成功但有警告仍算关闭。只取消已完成聊天的预测，不中断正在生成的回复。
        if committed.is_ok() && settings.prompt_suggestions != Some(true) {
            use tauri::Manager;
            if let Some(state) = app.try_state::<crate::AppState>() {
                state.processes.cancel_predictions();
            }
        }
        let result = match committed {
            Ok(Some(warning)) => Err(warning),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        (prev_home, result)
    };
    announce_settings(&app);
    // persist_settings reports committed-with-warnings as Err; the home change
    // is already on disk by then, so gate on the value, not on result.
    if prev_home != settings.codex_home {
        use tauri::Manager;
        if let Some(state) = app.try_state::<crate::AppState>() {
            crate::history::scanner::spawn_scan(
                std::sync::Arc::clone(&state.db),
                std::sync::Arc::clone(&state.sink),
            );
        }
    }
    result
}

/// 下一句预测由专用命令写入，避免其它端的整份设置回写覆盖最新开关。
/// 提交成功但返回警告时仍按磁盘值执行关闭清理，并广播给所有界面。
#[tauri::command]
pub fn set_prompt_suggestions<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    enabled: bool,
) -> Result<(), String> {
    let result = {
        let _guard = settings_write_lock();
        let mut settings = read_settings()?;
        settings.prompt_suggestions = Some(enabled);
        let committed = persist_settings_committed(&mut settings);
        if committed.is_ok() && !enabled {
            use tauri::Manager;
            if let Some(state) = app.try_state::<crate::AppState>() {
                state.processes.cancel_predictions();
            }
        }
        match committed {
            Ok(Some(warning)) => Err(warning),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        }
    };
    announce_settings(&app);
    result
}

/// Validate + persist + apply. The public command keeps reporting rejected
/// fields as an error, even though the sanitized snapshot was committed.
pub fn persist_settings(settings: &mut AppSettings) -> Result<(), String> {
    let _guard = settings_write_lock();
    match persist_settings_committed(settings)? {
        Some(warning) => Err(warning),
        None => Ok(()),
    }
}

/// Persist a settings snapshot while distinguishing failures before the
/// atomic write from warnings produced after the sanitized snapshot commits.
///
/// Callers doing a read→modify→write must hold [`settings_write_lock`]
/// across the whole cycle; this function only performs the write half.
pub(crate) fn persist_settings_committed(
    settings: &mut AppSettings,
) -> Result<Option<String>, String> {
    let path = crate::paths::settings_path();
    persist_settings_to(settings, &path)
}

fn persist_settings_to(
    settings: &mut AppSettings,
    path: &std::path::Path,
) -> Result<Option<String>, String> {
    normalize_pet_settings(settings);
    if settings
        .omp_openai_service_tier
        .as_deref()
        .is_some_and(|tier| !matches!(tier, "default" | "priority"))
    {
        return Err("Invalid OMP OpenAI service tier".to_string());
    }
    if settings
        .codex_service_tier
        .as_deref()
        .is_some_and(|tier| !matches!(tier, "default" | "priority"))
    {
        return Err("Invalid Codex service tier".to_string());
    }
    if settings.web_auth_enabled && settings.web_auth_key.is_none() {
        settings.web_auth_key = Some(generate_pair_key());
    } else if !settings.web_auth_enabled {
        settings.web_auth_key = None;
    }
    // The relay switch is session-only now: a switch position from an older
    // file lands in the flattened extras map (it is not a known field any
    // more) and would round-trip forever, so drop it before writing. The
    // relay's own address and key above stay — only the on/off position is
    // session state.
    settings.bin_overrides.remove("webRelayOn");
    discard_legacy_extension_settings(settings);
    let rejected = paths::reject_invalid_paths(settings);
    let content = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
    // Reject before persisting: an invalid proxy URL must not be saved (the
    // frontend rolls its drafts back on this error).
    crate::proxy::validate_proxy_settings(&settings)?;
    atomic_write(path, &content)?;

    let mut warnings = Vec::new();
    if !rejected.is_empty() {
        warnings.push(format!("rejected settings: {}", rejected.join("; ")));
    }
    // The snapshot is already durable here. Keep any future apply failure in
    // the committed-warning channel rather than misreporting it as a rollback.
    if let Err(error) = crate::proxy::apply_app_proxy_settings(&settings) {
        warnings.push(error);
    }
    // Infallible: an invalid home was already rejected above, and a stale
    // value simply leaves CODEX_HOME untouched.
    apply_codex_home(settings);
    Ok((!warnings.is_empty()).then(|| warnings.join("; ")))
}

/// Serialises every read-modify-write of settings.json. Without it two
/// writers — a timed key rotation and a relay start's address persist, say —
/// can each read the other's pre-write snapshot and the later write silently
/// drops the earlier one's field. It also keeps the pairing key's
/// compare-and-rotate atomic: two devices posting the same code must not both
/// be admitted.
static SETTINGS_WRITE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Hold across a full read→modify→persist of settings.json.
pub(crate) fn settings_write_lock() -> parking_lot::MutexGuard<'static, ()> {
    SETTINGS_WRITE_LOCK.lock()
}

/// Through the sink: the webview *and* every browser attached over the bridge
/// must see the new code, or a phone would keep showing one that is spent.
pub(crate) fn announce_settings<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use crate::event_sink::Emit;
    use tauri::Manager;
    if let Some(state) = app.try_state::<crate::AppState>() {
        state.emitters.emit_json("settings://changed", "null");
    } else {
        let _ = app.emit("settings://changed", ());
    }
}

#[cfg(test)]
mod tests;

/// Native window theme request for a settings value: `None` means "follow the
/// OS" — tao then keeps listening to system theme changes. An explicit
/// Dark/Light pin makes tao ignore later flips (tao 0.37 `update_theme`
/// returns early while `preferred_theme` is `Some`), which also freezes
/// WebView2's `prefers-color-scheme` media query.
///
/// Unrecognized values follow the OS instead of pinning anything.
pub(crate) fn preferred_window_theme(theme: &str) -> Option<tauri::Theme> {
    match theme {
        "dark" => Some(tauri::Theme::Dark),
        "light" => Some(tauri::Theme::Light),
        _ => None,
    }
}

#[tauri::command]
pub fn set_window_theme(app: tauri::AppHandle, theme: String) -> Result<(), String> {
    // Only Windows consumes these; reference unconditionally so macOS/Linux
    // builds don't warn.
    let _ = (&app, &theme);
    #[cfg(target_os = "windows")]
    {
        use tauri::Manager;
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.set_theme(preferred_window_theme(&theme));
        }
    }
    Ok(())
}

/// 立即重启应用。用于「标题栏样式」这类在启动时按设置建窗、只能重启生效的选项。
#[tauri::command]
pub fn restart_app(app: tauri::AppHandle) {
    app.restart();
}
