//! 单实例运行（上游 issue #1615）。
//!
//! 应用已经在跑时再次双击图标，起的是第二个进程：Tauri 默认每个进程各建自己
//! 的窗口，用户看到两份界面，两份界面还争用同一个会话库。这里用官方
//! `tauri-plugin-single-instance` 兜住——第二个进程把命令行与工作目录交给已有
//! 进程后立即退出，回调在已有进程里把主窗口恢复（最小化时）并前置聚焦。
//!
//! 换工作目录、带参数启动一律按「聚焦已有窗口」处理：本应用没有需要交给新进程
//! 处理的启动参数（`--mcp-lazy` / `--memory-mcp` 这些 MCP 模式在 `run()` 更早的
//! 分流里就退出，走不到 Builder），把参数排进已有窗口的队列只会多出一条没人
//! 消费的处理路径。真要有「交给新进程处理」的参数语义时再在这里扩展。

use tauri::{AppHandle, Manager, Runtime};

/// 第二次启动的回调：恢复并前置已有主窗口。
pub fn activate_main_window<R: Runtime>(app: &AppHandle<R>, _argv: Vec<String>, _cwd: String) {
    show_main_window(app);
}

/// 再次启动、点击程序坞或托盘图标和退出确认都要唤回同一个主窗口。
/// 启动尚未建窗时没有可唤回的窗口，稍后建窗会自动显示。
pub(crate) fn show_main_window<R: Runtime>(app: &AppHandle<R>) -> Option<tauri::Window<R>> {
    // 内置浏览器标签是子 webview。存在多个 webview 时 get_webview_window
    // 会返回 None，必须直接找它们共用的原生窗口。
    let window = app.get_window("main")?;
    // 顺序有意义：最小化的窗口 show() 不会还原，要先 unminimize。插件的第二个进程
    // 已调用 AllowSetForegroundWindow，所以这里的 set_focus 能真正抢到前台（否则
    // Windows 前台锁会把这次激活降级成任务栏闪烁）。
    if let Err(error) = window.unminimize() {
        eprintln!("[window] failed to unminimize main window: {error}");
    }
    if let Err(error) = window.show().and_then(|_| window.set_focus()) {
        eprintln!("[window] failed to bring main window forward: {error}");
    }
    Some(window)
}

#[cfg(test)]
mod tests {
    use tauri::Manager;

    #[test]
    fn restores_the_same_native_window_with_a_browser_tab_attached() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        assert!(super::show_main_window(app.handle()).is_none());
        tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let main = app.get_window("main").unwrap();
        main.add_child(
            tauri::WebviewBuilder::new("browser-tab", Default::default()),
            tauri::LogicalPosition::new(0, 0),
            tauri::LogicalSize::new(100, 100),
        )
        .unwrap();
        main.hide().unwrap();
        let restored = super::show_main_window(app.handle()).unwrap();
        assert_eq!(restored.label(), "main");
        assert_eq!(restored.webviews().len(), 2);
    }

    // The secondary process exits during plugin initialization. Moving any
    // crash cleanup above setup would delete live files before that exit.
    #[test]
    fn shared_cleanup_runs_only_after_single_instance_initialization() {
        let source = include_str!("lib.rs");
        let (_, run) = source.split_once("pub fn run() {").unwrap();
        let (before, setup) = run.split_once(".setup(|app| {").unwrap();
        assert!(before.contains("tauri_plugin_single_instance::init("));
        for sweep in [
            "engine::images::sweep_pasted_images()",
            "computer_use::sweep_mcp_injections()",
            "engine::sweep_staging_dirs()",
            "config::import_legacy_config_once()",
            "history::codex_image_budget::recover_interrupted_writes()",
        ] {
            assert!(!before.contains(sweep), "secondary process runs {sweep}");
            assert!(setup.contains(sweep), "primary process must run {sweep}");
        }
    }
}
