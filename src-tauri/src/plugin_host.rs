//! Narrow host capabilities exposed to plugins through `PluginContext`.
//! Every command reloads the installed plugin record and enforces its base
//! permission before touching the host. The returned structs are explicit
//! allowlists: engine credentials and full provider configuration never cross
//! this boundary.

use serde::{Deserialize, Serialize};
use tauri::Manager;

mod models;
mod sampling;
pub use models::{
    PluginModelCatalogEngine, PluginModelCatalogError, PluginModelCatalogResult, PluginModelSource,
};

const MIN_WINDOW_WIDTH: u32 = 640;
const MIN_WINDOW_HEIGHT: u32 = 480;
const MAX_WINDOW_DIMENSION: u32 = 32_768;
const MIN_VISIBLE_EDGE: i32 = 64;

fn require_permission(
    plugin_id: &str,
    permission: &str,
    enabled: bool,
    permissions: &[String],
) -> Result<(), String> {
    if !enabled {
        return Err(format!("{plugin_id}: plugin is disabled"));
    }
    if permissions.iter().any(|value| value == permission) {
        Ok(())
    } else {
        Err(format!("{plugin_id}: missing permission {permission}"))
    }
}

pub(crate) fn require_grant(plugin_id: &str, permission: &str) -> Result<(), String> {
    let (enabled, permissions) = crate::plugins::plugin_enabled_permissions(plugin_id)?;
    require_permission(plugin_id, permission, enabled, &permissions)
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PluginWindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginWindowSnapshot {
    pub bounds: PluginWindowBounds,
    pub state: &'static str,
    pub scale_factor: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginWechatWindow {
    pub bounds: PluginWindowBounds,
    pub executable: String,
}

fn validate_window_bounds_against_rects(
    bounds: PluginWindowBounds,
    monitors: &[(i32, i32, u32, u32)],
) -> Result<(), String> {
    if bounds.width < MIN_WINDOW_WIDTH || bounds.height < MIN_WINDOW_HEIGHT {
        return Err(format!(
            "invalid bounds: minimum window size is {MIN_WINDOW_WIDTH}x{MIN_WINDOW_HEIGHT}"
        ));
    }
    if bounds.width > MAX_WINDOW_DIMENSION || bounds.height > MAX_WINDOW_DIMENSION {
        return Err(format!(
            "invalid bounds: window dimensions may not exceed {MAX_WINDOW_DIMENSION}"
        ));
    }
    let right = i64::from(bounds.x) + i64::from(bounds.width);
    let bottom = i64::from(bounds.y) + i64::from(bounds.height);
    let visible = monitors
        .iter()
        .any(|&(monitor_x, monitor_y, monitor_width, monitor_height)| {
            let monitor_right = i64::from(monitor_x) + i64::from(monitor_width);
            let monitor_bottom = i64::from(monitor_y) + i64::from(monitor_height);
            let overlap_width =
                (right.min(monitor_right) - i64::from(bounds.x).max(i64::from(monitor_x))).max(0);
            let overlap_height =
                (bottom.min(monitor_bottom) - i64::from(bounds.y).max(i64::from(monitor_y))).max(0);
            overlap_width >= i64::from(MIN_VISIBLE_EDGE)
                && overlap_height >= i64::from(MIN_VISIBLE_EDGE)
        });
    if !visible {
        return Err(format!(
            "invalid bounds: at least {MIN_VISIBLE_EDGE}x{MIN_VISIBLE_EDGE} physical pixels must remain visible on a connected monitor"
        ));
    }
    Ok(())
}

fn validate_window_bounds(
    bounds: PluginWindowBounds,
    monitors: &[tauri::Monitor],
) -> Result<(), String> {
    let rects = monitors
        .iter()
        .map(|monitor| {
            let position = monitor.position();
            let size = monitor.size();
            (position.x, position.y, size.width, size.height)
        })
        .collect::<Vec<_>>();
    validate_window_bounds_against_rects(bounds, &rects)
}

/// Second-pass request size so the observable outer size lands on `target`:
/// subtract however much the first request overshot (client-area sizing plus
/// non-client chrome). Negative or zero results fall back to the target
/// itself — a degenerate chrome larger than the window must not reach the OS.
fn correct_for_chrome(target: u32, produced: u32) -> u32 {
    let corrected = target as i64 - (produced as i64 - target as i64);
    if corrected <= 0 {
        target
    } else {
        corrected as u32
    }
}

fn main_window(app: &tauri::AppHandle) -> Result<tauri::WebviewWindow, String> {
    app.get_webview_window("main")
        .ok_or_else(|| "main window is unavailable".to_string())
}

#[tauri::command]
pub async fn plugin_window_state(
    app: tauri::AppHandle,
    plugin_id: String,
) -> Result<PluginWindowSnapshot, String> {
    require_grant(&plugin_id, "host:window")?;
    let window = main_window(&app)?;
    let position = window.outer_position().map_err(|error| error.to_string())?;
    let size = window.outer_size().map_err(|error| error.to_string())?;
    let state = if window.is_fullscreen().map_err(|error| error.to_string())? {
        "fullscreen"
    } else if window.is_minimized().map_err(|error| error.to_string())? {
        "minimized"
    } else if window.is_maximized().map_err(|error| error.to_string())? {
        "maximized"
    } else {
        "normal"
    };
    Ok(PluginWindowSnapshot {
        bounds: PluginWindowBounds {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
        },
        state,
        scale_factor: window.scale_factor().map_err(|error| error.to_string())?,
    })
}

#[tauri::command]
pub async fn plugin_window_set_normal_bounds(
    app: tauri::AppHandle,
    plugin_id: String,
    bounds: PluginWindowBounds,
) -> Result<PluginWindowSnapshot, String> {
    require_grant(&plugin_id, "host:window")?;
    let window = main_window(&app)?;
    if window.is_fullscreen().map_err(|error| error.to_string())?
        || window.is_minimized().map_err(|error| error.to_string())?
        || window.is_maximized().map_err(|error| error.to_string())?
    {
        return Err("main window must be in normal state before changing bounds".to_string());
    }
    let monitors = window
        .available_monitors()
        .map_err(|error| error.to_string())?;
    if monitors.is_empty() {
        return Err("no connected monitor is available".to_string());
    }
    validate_window_bounds(bounds, &monitors)?;
    // Physical coordinates avoid silently applying the primary monitor's DPI
    // to a position intended for a differently scaled secondary monitor.
    window
        .set_size(tauri::Size::Physical(tauri::PhysicalSize::new(
            bounds.width,
            bounds.height,
        )))
        .map_err(|error| error.to_string())?;
    window
        .set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(
            bounds.x, bounds.y,
        )))
        .map_err(|error| error.to_string())?;
    // Self-calibration: set_size targets the client area on Windows/WebView2,
    // so the observable outer window lands larger by the non-client chrome
    // (borders + title bar — the "missing 38px" at 100% DPI, ~47px at 125%).
    // Measure the produced outer size and issue one corrected request so the
    // outer bounds equal the contract values exactly, whatever the chrome.
    let produced = window.outer_size().map_err(|error| error.to_string())?;
    let fix_w = correct_for_chrome(bounds.width, produced.width);
    let fix_h = correct_for_chrome(bounds.height, produced.height);
    if fix_w != bounds.width || fix_h != bounds.height {
        window
            .set_size(tauri::Size::Physical(tauri::PhysicalSize::new(
                fix_w, fix_h,
            )))
            .map_err(|error| error.to_string())?;
    }
    // The requested position is honored as validated: plugins pair this with
    // sampleWechat() to dock the main window, so re-centering here would
    // silently discard the contract's x/y.
    plugin_window_state(app, plugin_id).await
}

#[tauri::command]
pub async fn plugin_window_sample_wechat(plugin_id: String) -> Result<PluginWechatWindow, String> {
    require_grant(&plugin_id, "host:window")?;
    #[cfg(windows)]
    {
        sampling::sample_wechat_window_native()
    }
    #[cfg(not(windows))]
    {
        Err(sampling::unsupported_platform_error())
    }
}

#[tauri::command]
pub async fn plugin_list_engines(
    plugin_id: String,
) -> Result<Vec<crate::engine::EngineInfo>, String> {
    require_grant(&plugin_id, "host:models")?;
    crate::engine::list_engines().await
}

#[tauri::command]
pub async fn plugin_list_engine_models(
    state: tauri::State<'_, crate::AppState>,
    plugin_id: String,
    engine: String,
    workspace: Option<String>,
) -> Result<crate::engine::models::EngineCatalog, String> {
    require_grant(&plugin_id, "host:models")?;
    let engines = crate::engine::list_engines().await?;
    if !engines.iter().any(|entry| entry.id == engine) {
        return Err(format!("unknown engine: {engine}"));
    }
    // Error strings from the engine layer may embed endpoint URLs; plugins
    // get the same sanitized message as the aggregate catalog.
    crate::engine::models::list_engine_models(state, engine, workspace, None, None)
        .await
        .map_err(|_| "model catalog unavailable".to_string())
}

#[tauri::command]
pub async fn plugin_model_catalog(
    state: tauri::State<'_, crate::AppState>,
    plugin_id: String,
    workspace: Option<String>,
    refresh_providers: Option<bool>,
) -> Result<PluginModelCatalogResult, String> {
    require_grant(&plugin_id, "host:models")?;
    models::catalog(state, workspace, refresh_providers).await
}

#[cfg(test)]
mod tests;
