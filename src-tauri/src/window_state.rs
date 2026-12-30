//! 主窗口几何与状态持久化（上游 issue #1381）。
//!
//! 窗口大小/位置/最大化/全屏在退出时丢失，重开一律回到硬编码的 1400×900 与
//! 系统摆放的位置。这里用独立的 `window-state.json` 记住这些状态，与
//! `settings.json` 解耦：窗口几何在拖动时每秒变多次，而 settings.json 的写入
//! 是全局串行化的 read-modify-write，混在一起会放大丢字段的风险。
//!
//! 四条关键语义：
//! - **最大化/全屏不覆盖普通几何**：最大化后 `inner_size()` 返回屏幕尺寸，
//!   当成普通尺寸保存后用户就再也回不到原窗口大小；
//! - **越界即丢弃**：保存的矩形必须与某个显示器工作区有足够交集，否则该副屏
//!   已断开（或分辨率/缩放变了），恢复默认居中的窗口；
//! - **坐标单位跟随平台**：Windows/Linux 记物理像素，macOS 记逻辑点（见
//!   [`LOGICAL_UNITS`]），保证窗口与各显示器在同一套坐标里比较、摆放；
//! - **写盘节流**：Resized/Moved 只更新内存快照，最后一次变化 500 ms 后落盘，
//!   退出时立即 flush。写文件复用 `settings::atomic_write`，崩溃不留半截 JSON。

mod geometry;
mod writer;

use geometry::{display_from, to_record_units, LOGICAL_UNITS};
pub(crate) use geometry::{
    resolve, state_after_event, Display, Placement, Rect, Resolution, SavedState,
};
pub(crate) use writer::flush;

use std::path::{Path, PathBuf};
use tauri::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, WebviewWindow};

// ==================== 磁盘 ====================

pub(crate) fn state_path() -> PathBuf {
    crate::paths::app_home().join("window-state.json")
}

fn read_at(path: &Path) -> Option<SavedState> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<SavedState>(&text) {
        Ok(state) if state.is_plausible() => Some(state),
        Ok(_) => {
            eprintln!("[window] ignoring implausible window-state.json");
            None
        }
        Err(error) => {
            eprintln!("[window] ignoring unreadable window-state.json: {error}");
            None
        }
    }
}

fn write_at(path: &Path, state: &SavedState) {
    let Ok(json) = serde_json::to_string_pretty(state) else {
        return;
    };
    if let Err(error) = crate::settings::atomic_write(path, &format!("{json}\n")) {
        eprintln!("[window] failed to persist window state: {error}");
    }
}

// ==================== 运行期跟踪 ====================

/// 窗口当前的几何（内容区尺寸 + 外框位置，已换算成记录用的坐标单位）与缩放
/// 系数。窗口已经销毁时读不到几何，返回 `None`。
fn measure(window: &WebviewWindow) -> Option<(Rect, f64)> {
    let (Ok(size), Ok(position)) = (window.inner_size(), window.outer_position()) else {
        return None;
    };
    let scale_factor = window.scale_factor().unwrap_or(1.0);
    let physical = Rect {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    };
    Some((
        to_record_units(physical, scale_factor, LOGICAL_UNITS),
        scale_factor,
    ))
}

/// 按记录用的坐标单位摆放窗口：先摆位置再定尺寸。
///
/// 先改尺寸时系统会按旧位置/旧显示器的工作区算一次约束，窗口尺寸随后被改小而
/// 记录不一致。macOS 用逻辑点摆放，与窗口此刻落在哪块屏、倍数多少无关。
fn place(window: &WebviewWindow, rect: Rect) -> Result<(), String> {
    if LOGICAL_UNITS {
        window
            .set_position(LogicalPosition::new(f64::from(rect.x), f64::from(rect.y)))
            .map_err(|e| format!("set window position: {e}"))?;
        window
            .set_size(LogicalSize::new(
                f64::from(rect.width),
                f64::from(rect.height),
            ))
            .map_err(|e| format!("set window size: {e}"))
    } else {
        window
            .set_position(PhysicalPosition::new(rect.x, rect.y))
            .map_err(|e| format!("set window position: {e}"))?;
        window
            .set_size(PhysicalSize::new(rect.width, rect.height))
            .map_err(|e| format!("set window size: {e}"))
    }
}

/// 按窗口**当前**状态合并快照。
///
/// 读取时机是关键：Windows 上最大化/还原时 `Resized` 事件先于窗口标志更新，
/// 在事件回调里读 `is_maximized()` 会拿到 false，把屏幕尺寸当成普通尺寸记下来，
/// 之后取消最大化就回不到原窗口大小。因此几何与标志一律在落盘前（事件已静默
/// 500 ms）重新采样，而不是在事件时刻。
/// 窗口已经销毁时读不到几何：返回 `None`，调用方保留原快照。
/// （`Destroyed` 之后也走一次 flush，那时 `is_maximized()` 会报错并被当成
/// false，若照常采样会把「最大化」标志抹掉。）
fn sample(window: &WebviewWindow, previous: &SavedState) -> Option<SavedState> {
    let (rect, scale_factor) = measure(window)?;
    Some(state_after_event(
        previous,
        (rect.width, rect.height),
        (rect.x, rect.y),
        window.is_maximized().unwrap_or(false),
        window.is_fullscreen().unwrap_or(false),
        scale_factor,
    ))
}

/// 建窗后调用：应用恢复结论、显示窗口，然后开始跟踪后续变化。
///
/// 窗口以 `visible(false)` 建出来，几何与标志先应用再 `show()`，避免先闪一下
/// 默认尺寸再跳到目标位置。macOS 的原生全屏需要窗口可见才能进入 space 动画，
/// 所以那里在 show 之后再切全屏。
pub(crate) fn apply_and_track(
    window: &WebviewWindow,
    resolution: &Resolution,
    saved: Option<SavedState>,
) -> Result<(), String> {
    let scale_factor = window.scale_factor().unwrap_or(1.0);
    let rect = match resolution.placement {
        Placement::Restore(rect) | Placement::Default(rect) => rect,
    };
    place(window, rect)?;
    #[cfg(not(target_os = "macos"))]
    {
        window
            .set_fullscreen(resolution.fullscreen)
            .map_err(|e| format!("set fullscreen: {e}"))?;
    }
    // 最大化在 show 之前设置：几何已经摆好，因此系统记录的「还原矩形」就是
    // 保存的普通几何；show 之后再最大化会先闪一下普通尺寸。
    if resolution.maximized && !resolution.fullscreen {
        window
            .maximize()
            .map_err(|e| format!("maximize window: {e}"))?;
    }
    window.show().map_err(|e| format!("show window: {e}"))?;
    #[cfg(target_os = "macos")]
    {
        window
            .set_fullscreen(resolution.fullscreen)
            .map_err(|e| format!("set fullscreen: {e}"))?;
    }

    // 跟踪器的初始快照取恢复后的实际状态。有可用记录时直接沿用它的普通几何：
    // 最大化/全屏期间测量到的是屏幕尺寸，不能当成普通尺寸写回。
    let initial = saved
        .filter(|state| state.is_plausible())
        .map(|state| SavedState {
            maximized: resolution.maximized,
            fullscreen: resolution.fullscreen,
            scale_factor,
            ..state
        })
        .unwrap_or_else(|| {
            let (rect, _) = measure(window).unwrap_or((
                Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
                scale_factor,
            ));
            SavedState {
                width: rect.width,
                height: rect.height,
                x: rect.x,
                y: rect.y,
                scale_factor,
                maximized: resolution.maximized,
                fullscreen: resolution.fullscreen,
            }
        });
    writer::track(window, initial);
    Ok(())
}

/// 启动流程的入口：读记录、按显示器校验，返回恢复结论（建窗前调用）。
pub(crate) fn restore_plan(app: &tauri::AppHandle) -> (Resolution, Option<SavedState>) {
    let saved = read_at(&state_path());
    let display = |monitor: &tauri::Monitor| {
        let area = monitor.work_area();
        let work_area = Rect {
            x: area.position.x,
            y: area.position.y,
            width: area.size.width,
            height: area.size.height,
        };
        display_from(work_area, monitor.scale_factor(), LOGICAL_UNITS)
    };
    // displays[0] 必须是主显示器：默认摆放以它为中心。
    let mut displays: Vec<Display> = app
        .primary_monitor()
        .ok()
        .flatten()
        .iter()
        .map(display)
        .collect();
    for monitor in app.available_monitors().unwrap_or_default() {
        let next = display(&monitor);
        if !displays.iter().any(|known| known.area == next.area) {
            displays.push(next);
        }
    }
    let resolution = resolve(saved.as_ref(), &displays);
    (resolution, saved)
}

#[cfg(test)]
mod tests;
