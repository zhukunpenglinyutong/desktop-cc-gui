//! Debounced writes and synchronous shutdown flush share one tracker.

use super::{sample, state_path, write_at, SavedState};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tauri::WebviewWindow;

/// 最后一次几何变化后等待这么久再落盘，避免拖动过程中高频写文件。
const DEBOUNCE: Duration = Duration::from_millis(500);

struct Tracker {
    window: WebviewWindow,
    path: PathBuf,
    pending: PendingWrite,
}

#[derive(Clone)]
struct PendingWrite {
    state: SavedState,
    dirty: bool,
    last_change: Instant,
}

impl PendingWrite {
    fn mark_dirty(&mut self, now: Instant) {
        self.dirty = true;
        self.last_change = now;
    }

    fn ready(&self, now: Instant) -> bool {
        self.dirty && now.saturating_duration_since(self.last_change) >= DEBOUNCE
    }

    // Reject a late result if a newer sample replaced the state while we were outside the lock.
    fn commit(&mut self, previous: &SavedState, next: SavedState) -> Option<SavedState> {
        if self.state != *previous {
            return None;
        }
        self.dirty = false;
        if next == *previous {
            return None;
        }
        self.state = next.clone();
        Some(next)
    }

    // The last measurement may be missing after Destroyed. Still persist the last valid sample.
    fn flush(&mut self, previous: &SavedState, next: Option<SavedState>) -> SavedState {
        if let Some(next) = next.filter(|_| self.state == *previous) {
            self.state = next;
        }
        self.dirty = false;
        self.state.clone()
    }
}

static TRACKER: parking_lot::Mutex<Option<Tracker>> = parking_lot::Mutex::new(None);

pub(super) fn track(window: &WebviewWindow, initial: SavedState) {
    {
        let mut guard = TRACKER.lock();
        *guard = Some(Tracker {
            window: window.clone(),
            path: state_path(),
            pending: PendingWrite {
                state: initial,
                dirty: false,
                last_change: Instant::now(),
            },
        });
    }
    ensure_writer();
    // 恢复请求不一定原样生效：系统可能按工作区钳制尺寸；macOS 上 tao 的
    // set_position / set_size / maximize / set_fullscreen 还是派发到主队列异步
    // 执行的，此刻立即采样读到的是建窗时的默认几何且「未最大化」——它会覆盖
    // 普通几何，随后窗口被最大化，这份默认几何就一直被当成普通尺寸保留下去。
    // 所以这里只标记有变化，由写盘线程在几何静默 500 ms 后统一重采样。
    mark_dirty();

    window.on_window_event(|event| match event {
        // 只标记有变化：几何与最大化/全屏标志在落盘前统一重采样，避免事件
        // 时刻的标志与几何不同步（最大化时 `is_maximized()` 会晚一步为 true）。
        tauri::WindowEvent::Resized(_)
        | tauri::WindowEvent::Moved(_)
        | tauri::WindowEvent::ScaleFactorChanged { .. } => mark_dirty(),
        tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed => flush(),
        _ => {}
    });
}

/// 取一份锁外的采样任务：窗口句柄 + 当前快照。窗口 API 会同步等待主线程，
/// 必须在释放跟踪表锁之后再调用，否则主线程处理窗口事件时抢同一把锁会死锁。
fn take_job() -> Option<(WebviewWindow, PathBuf, PendingWrite)> {
    let guard = TRACKER.lock();
    let tracker = guard.as_ref()?;
    Some((
        tracker.window.clone(),
        tracker.path.clone(),
        tracker.pending.clone(),
    ))
}

fn commit(previous: &SavedState, next: SavedState) -> Option<(PathBuf, SavedState)> {
    let mut guard = TRACKER.lock();
    let tracker = guard.as_mut()?;
    let state = tracker.pending.commit(previous, next)?;
    Some((tracker.path.clone(), state))
}

/// 落盘线程只在第一次跟踪时启动；它按 200 ms 粒度检查「最后一次变化是否
/// 已静默超过 DEBOUNCE」，满足才写盘，因此拖动过程中不会产生写放大。
fn ensure_writer() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::thread::Builder::new()
            .name("window-state-writer".into())
            .spawn(|| loop {
                std::thread::sleep(Duration::from_millis(200));
                let Some((window, _path, job)) = take_job() else {
                    continue;
                };
                if !job.ready(Instant::now()) {
                    continue;
                }
                // 落盘前重采样：此时最大化/全屏标志已经稳定。
                let Some(next) = sample(&window, &job.state) else {
                    continue;
                };
                if let Some((path, state)) = commit(&job.state, next) {
                    write_at(&path, &state);
                }
            })
            .ok();
    });
}

/// 事件只负责标记「有变化」；真正的采样在落盘前统一做（见 `sample`）。
fn mark_dirty() {
    let mut guard = TRACKER.lock();
    if let Some(tracker) = guard.as_mut() {
        tracker.pending.mark_dirty(Instant::now());
    }
}

/// 退出路径：先重采样（窗口通常仍然可读），再同步落盘。
pub(crate) fn flush() {
    let Some((window, path, job)) = take_job() else {
        return;
    };
    let next = sample(&window, &job.state);
    let pending = {
        let mut guard = TRACKER.lock();
        guard
            .as_mut()
            .map(|tracker| tracker.pending.flush(&job.state, next))
    };
    if let Some(state) = pending {
        write_at(&path, &state);
    }
}

#[cfg(test)]
mod tests;
