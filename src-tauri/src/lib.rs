pub mod agent_catalog;
pub mod app_info;
pub mod app_menu;
pub mod baidu_tongji;
pub mod bots;
pub mod browser;
pub mod cc_switch;
pub mod cli_lifecycle;
pub mod clipboard;
pub mod computer_use;
pub mod config;
pub mod creator_skill;
pub mod cu_overlay;
pub mod db;
pub mod dsh_host;
pub mod engine;
pub mod event_sink;
pub mod files;
pub mod fonts;
pub mod git;
pub mod git_ignore;
pub mod git_worktree;
pub mod history;
pub mod mcp;
pub mod mcp_server;
pub mod memory;
pub mod metrics;
pub mod mission;
pub mod open_app;
pub mod paths;
pub mod pet_overlay;
pub mod pets;
pub mod plugin_caps;
pub mod plugin_host;
pub mod plugin_usage;
pub mod plugins;
pub mod preview_protocol;
pub mod prompts;
pub mod provider_files;
pub mod provider_models;
pub mod proxy;
pub mod quit_guard;
pub mod relay;
pub mod scoped_asset;
pub mod settings;
pub mod single_instance;
pub mod skills_hub;
pub mod slash_commands;
pub mod terminal;
pub mod translate;
pub mod updater;
pub mod usage_limits;
pub mod usage_stats;
pub mod web;
pub mod window_state;
mod workspace_extensions;

mod desktop_commands;
#[cfg(any(windows, target_os = "linux", test))]
mod tray;

use std::sync::Arc;
use tauri::Emitter;
use tauri::Manager;

pub struct AppState {
    pub db: Arc<db::Db>,
    pub sink: Arc<event_sink::EventSink>,
    pub terminal_sink: Arc<event_sink::EventSink>,
    /// 插件 agent 轮次（plugin_agent_start）的独立事件流：与聊天引擎流
    /// 隔离，chat store 不会把插件 run 当孤儿会话收养。
    pub plugin_sink: Arc<event_sink::EventSink>,
    /// 任务工作台 agent 节点的独立事件流（mission-agent://event）。
    pub mission_sink: Arc<event_sink::EventSink>,
    /// Webview + any attached web-access broadcasters (web.rs).
    pub emitters: Arc<event_sink::BroadcastEmit>,
    pub terminals: terminal::TerminalRegistry,
    pub processes: Arc<engine::ProcessRegistry>,
    pub web: web::WebAccessState,
    pub relay: relay::RelayState,
    pub dsh_host: std::sync::Arc<dsh_host::DshHostState>,
    pub opencode_server: std::sync::Arc<engine::opencode_server::OpencodeServerState>,
    pub omp_daemon: std::sync::Arc<engine::omp_daemon::OmpDaemonState>,
    /// In-flight worktree creations (git_worktree_create) by creationId —
    /// the cancel command signals through this registry.
    pub worktree_creations: git_worktree::CreationRegistry,
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    paths::ensure_dirs().expect("failed to create app home");
    // MCP proxy mode: `--mcp-lazy -- <server command…>` starts the real
    // server on first use (mcp/lazy.rs). Checked first and only at argv[1]:
    // the wrapped command may itself carry `--memory-mcp` and friends.
    if std::env::args().nth(1).as_deref() == Some(mcp::lazy::FLAG) {
        if let Err(error) = mcp::lazy::serve(std::env::args().skip(2).collect()) {
            eprintln!("[mcp-lazy] {error}");
            std::process::exit(1);
        }
        return;
    }
    // Legacy computer-use MCP mode: the driver is the separate
    // `ccgui-computer-use` binary now; an engine config written before the
    // split is forwarded to it. stdout is the protocol channel, so no Tauri
    // runtime — and nothing that prints to stdout — may start here.
    if std::env::args().any(|arg| arg == computer_use::LEGACY_MCP_FLAG) {
        std::process::exit(computer_use::forward_to_helper());
    }
    // MCP server mode: engine CLIs spawn this binary as the per-bot memory
    // tool (`--memory-mcp --bot-id <id>`, see engine/*). Same stdout rule.
    if std::env::args().any(|arg| arg == "--memory-mcp") {
        if let Err(error) = memory::mcp::serve_stdio() {
            eprintln!("[memory] MCP server exited: {error}");
            std::process::exit(1);
        }
        return;
    }
    configure_process();
    // 单实例必须注册为第一个插件（官方要求）：插件按注册顺序执行，第二个进程
    // 要在其它插件的 setup 与建窗之前就被识别并退出，否则它会照常开一个窗口。
    // 它对本实例的开销只是建一个隐藏的消息窗口与命名互斥量。
    let builder = tauri::Builder::default().plugin(tauri_plugin_single_instance::init(
        single_instance::activate_main_window,
    ));

    install_desktop_plugins(builder)
        .setup(|app| {
            // Only the primary process can treat shared files as crash leftovers.
            // A secondary launch must not discard pending uploads or live MCP entries.
            engine::images::sweep_pasted_images();
            computer_use::sweep_mcp_injections();
            config::import_legacy_config_once();
            history::codex_image_budget::recover_interrupted_writes();
            let db = Arc::new(db::Db::open().expect("failed to open app db"));
            // Sweep per-send credential staging left behind by a crash.
            engine::sweep_staging_dirs();
            import_legacy_data(&db);
            install_services(app, db)?;
            start_background_services(app);
            create_main_window(app);
            Ok(())
        })
        .on_window_event(on_window_event)
        .invoke_handler(desktop_commands::HANDLER)
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(on_app_event);
}

fn configure_process() {
    // A .app launched from Finder/Launchpad gets the launchd PATH
    // (/usr/bin:/bin:…), so `which::which` can't see CLIs installed via
    // homebrew/npm/nvm and every engine greys out. Adopt the login shell's
    // PATH before any detection/spawn runs.
    adopt_login_shell_path();
    // Apply the persisted network proxy to this process's env before any
    // engine/terminal spawn, so children inherit HTTP(S)_PROXY/ALL_PROXY.
    if let Ok(settings) = settings::read_settings() {
        if let Err(error) = proxy::apply_app_proxy_settings(&settings) {
            eprintln!("[proxy] failed to apply persisted proxy settings: {error}");
        }
        settings::apply_codex_home(&settings);
    }
}

fn install_desktop_plugins(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    plugins::asset_protocol::register(preview_protocol::register(scoped_asset::register(builder)))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_process::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    // Esc-to-stop: only fires while a computer-use run armed
                    // it (computer_use::computer_use_set_active), so Esc is
                    // never swallowed outside a session.
                    if event.state == tauri_plugin_global_shortcut::ShortcutState::Pressed
                        && computer_use::esc_armed()
                    {
                        let _ = app.emit(computer_use::ESCAPE_EVENT, ());
                    }
                })
                .build(),
        )
}

fn import_legacy_sidebar(
    workspaces: Result<(), String>,
    groups: impl FnOnce() -> Result<(), String>,
) {
    // Groups consume pending assignments and set their own completion flag.
    // Leave both for the next launch until the workspace rows have committed.
    if let Err(error) = workspaces {
        eprintln!("[db] legacy workspace import failed: {error}");
    } else if let Err(error) = groups() {
        eprintln!("[settings] legacy group import failed: {error}");
    }
}

fn import_legacy_data(db: &db::Db) {
    import_legacy_sidebar(db::import_legacy_workspaces_once(db), || {
        settings::import_legacy_groups_once(db)
    });

    if let Err(error) = bots::import_legacy_app_agents_once(db) {
        // Same non-fatal rule: the `#` picker simply starts empty.
        eprintln!("[bots] legacy agent import failed: {error}");
    }
    // v1 agents.json → bots/<id>/ (idempotent, keeps a .bak). Runs
    // after the legacy-app import so both sources land in one pass.
    match bots::migrate_agents_once(db) {
        Ok(0) => {}
        Ok(count) => eprintln!("[bots] migrated {count} agent(s) to bots"),
        Err(error) => eprintln!("[bots] agent→bot migration failed: {error}"),
    }
    if let Err(error) = prompts::import_legacy_prompts_once(db) {
        // Same non-fatal rule: the `!` picker simply starts empty.
        eprintln!("[prompts] legacy prompt import failed: {error}");
    }
}

fn install_services(app: &mut tauri::App, db: Arc<db::Db>) -> std::io::Result<()> {
    // files.rs commands inject State<'_, Arc<db::Db>> for workspace
    // confinement, so the Arc itself must be managed alongside.
    app.manage(Arc::clone(&db));
    let emitters = event_sink::BroadcastEmit::new(Arc::new(app.handle().clone()));
    {
        use event_sink::Emit;
        let emitters = Arc::clone(&emitters);
        engine::resolve::on_search_paths_changed(move || {
            emitters.emit_json(event_sink::SEARCH_PATHS_CHANGED_EVENT, "null");
        });
    }
    let state = AppState {
        db,
        sink: event_sink::EventSink::new(emitters.clone()),
        terminal_sink: event_sink::EventSink::with_name(
            emitters.clone(),
            terminal::TERMINAL_OUTPUT_EVENT,
        ),
        plugin_sink: event_sink::EventSink::with_name(
            emitters.clone(),
            event_sink::PLUGIN_AGENT_EVENT_NAME,
        ),
        mission_sink: event_sink::EventSink::with_name(
            emitters.clone(),
            event_sink::MISSION_AGENT_EVENT_NAME,
        ),
        emitters,
        terminals: terminal::TerminalRegistry::default(),
        processes: Arc::new(engine::ProcessRegistry::default()),
        web: web::WebAccessState::default(),
        relay: relay::RelayState::default(),
        dsh_host: std::sync::Arc::new(dsh_host::DshHostState::default()),
        opencode_server: std::sync::Arc::new(
            engine::opencode_server::OpencodeServerState::default(),
        ),
        omp_daemon: std::sync::Arc::new(engine::omp_daemon::OmpDaemonState::default()),
        worktree_creations: git_worktree::CreationRegistry::default(),
    };
    // Clone what the initial scan needs before state moves into manage.
    let scan_db = Arc::clone(&state.db);
    let scan_sink = Arc::clone(&state.sink);
    app.manage(state);
    // Provider commands inject State<'_, ConfigStore> directly (not
    // via AppState), so the store must be managed as its own type —
    // otherwise every provider mutation panics with "state() called
    // before manage()".
    app.manage(config::ConfigStore::default());
    // 设置 → MCP 服务: managed before the window exists, which reads its
    // status on the settings page; comes back on when left on.
    app.manage(mcp_server::McpServerState::default());
    mcp_server::spawn_autostart(app.handle());
    // Virtual cursor overlay + its loopback control channel: the
    // ccgui-computer-use helper posts action targets here so the
    // blue pointer can follow the agent.
    if let Err(error) = cu_overlay::init(app.handle()) {
        eprintln!("[cu-overlay] init failed (overlay disabled): {error}");
    }
    // One Baidu Tongji page view per launch, built and sent by the
    // backend; no remote script ever runs in a webview.
    baidu_tongji::spawn_startup_pageview(app.handle());
    app.manage(metrics::MetricsState::load().map_err(std::io::Error::other)?);
    // Keep the pairing key from lingering: while the switch is on, a
    // fresh code is minted every ten minutes and broadcast.
    {
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(600));
            loop {
                interval.tick().await;
                let _ = crate::settings::rotate_web_auth_key(&handle);
            }
        });
    }
    // Initial history scan, non-blocking.
    app.manage(history::codex_titles::watch(
        scan_db.clone(),
        scan_sink.clone(),
    ));
    history::scanner::spawn_scan(scan_db, scan_sink);
    Ok(())
}

fn start_background_services(app: &tauri::App) {
    // DSH host autostart: adopt-or-spawn in the background only when
    // the switch is on, the engine is enabled and `dsh` is installed
    // (dsh_host::autostart_allowed) — otherwise port 3080 is not even
    // probed. Failures are logged, never fatal to startup.
    {
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            let settings = settings::read_settings().unwrap_or_default();
            if !dsh_host::autostart_allowed(&settings) {
                return;
            }
            let state = handle.state::<AppState>();
            match dsh_host::ensure_host(&state.dsh_host, &settings).await {
                Ok(()) => {
                    engine::models::invalidate_local_catalog("dsh");
                    let _ = handle.emit(dsh_host::HOST_CHANGED_EVENT, true);
                }
                Err(error) => {
                    eprintln!("[dsh] autostart failed: {error}");
                }
            }
        });
    }
    // Relay 无人值守 autostart: the tunnel comes back on launch only
    // when the user asked for it — the relay switch itself is
    // session-only, so a plain relaunch starts with it off. Failures
    // are logged, never fatal; the running task retries the dial by
    // itself from there.
    {
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            let settings = settings::read_settings().unwrap_or_default();
            let Some((url, key)) = relay::autostart_target(&settings) else {
                return;
            };
            if let Err(error) = relay::web_relay_start(handle, url, key).await {
                eprintln!("[relay] unattended autostart failed: {error}");
            }
        });
    }
    // Web access autostart (设置 → 远程访问 → 内网访问: 随应用自动开启)
    {
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            let settings = settings::read_settings().unwrap_or_default();
            if settings.web_access_auto_start == Some(true) {
                match web::web_access_start(handle).await {
                    Ok(info) => println!("[web] autostart listening on port {}", info.port),
                    Err(error) => eprintln!("[web] autostart failed: {error}"),
                }
            }
        });
    }
    // Dev convenience: `CCGUI_WEB_AUTOSTART=1 pnpm dev` starts the LAN
    // bridge at launch. Copy the pairing URL from Settings. It includes a
    // token and must never be written to startup logs.
    #[cfg(debug_assertions)]
    if std::env::var_os("CCGUI_WEB_AUTOSTART").is_some() {
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            match web::web_access_start(handle).await {
                Ok(info) => println!("[web] dev autostart listening on port {}", info.port),
                Err(error) => eprintln!("[web] autostart failed: {error}"),
            }
        });
    }
}

fn create_main_window(app: &mut tauri::App) {
    // 窗口在 setup 末尾创建（tauri.conf.json 不再声明 windows），这样能按持久化
    // 设置决定装饰：Windows 可选仿 mac 自绘标题栏（decorations=false + shadow，
    // 保留 DWM 阴影与四边缩放），macOS 保持 Overlay + 系统原生红绿灯（与原配置
    // 一致）。放在 manage(state) 之后：窗口一开始加载前端就会 invoke 命令，
    // 状态必须已经就位。设置改动需重启应用。
    #[cfg(target_os = "windows")]
    let settings = settings::read_settings().unwrap_or_default();
    // 窗口大小/位置/最大化/全屏跨启动记忆（issue #1381）。窗口以隐藏
    // 状态建出来，几何与状态先应用再 show，避免先闪默认尺寸。
    let (window_restore, saved_window) = window_state::restore_plan(app.handle());
    let mut window_builder =
        tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::App("index.html".into()))
            .title("CC GUI")
            .inner_size(1400.0, 900.0)
            .min_inner_size(900.0, 600.0)
            // 隐藏建窗，摆好几何再 show：最大化必须发生在几何之后，否则系统
            // 记录的「还原矩形」是建窗默认值，取消最大化会跳回错误尺寸。
            .visible(false);
    #[cfg(target_os = "macos")]
    {
        // 原 tauri.conf.json: titleBarStyle "Overlay" + hiddenTitle true。
        window_builder = window_builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true);
    }
    #[cfg(target_os = "windows")]
    {
        let mac_like = settings.titlebar == "mac";
        window_builder = window_builder.decorations(!mac_like);
        if mac_like {
            // 无装饰窗口默认没有 DWM 阴影；打开它保住阴影（也让四边缩放走原生路径）。
            window_builder = window_builder.shadow(true);
        }
    }
    let main_window = window_builder
        .build()
        .expect("failed to create main window");
    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::WidgetExt;
        // Tao restores windows with GTK show_all(). After the initial show,
        // leave visibility of the webviews in this container to BrowserPane.
        // Setting no_show_all on the individual views would also block Wry's
        // own show_all() when the user switches back to a browser tab.
        match main_window.default_vbox() {
            Ok(container) if container.get_visible() => container.set_no_show_all(true),
            Ok(container) => {
                container.connect_show(|widget| widget.set_no_show_all(true));
            }
            Err(error) => eprintln!("[window] cannot preserve browser visibility: {error}"),
        }
    }
    if let Err(error) = window_state::apply_and_track(&main_window, &window_restore, saved_window) {
        eprintln!("[window] restore failed, showing default window: {error}");
        let _ = main_window.show();
    }
    // Replace the automatic macOS menu with the same one minus its
    // Close Window (⌘W) item; the frontend shortcut runtime owns that
    // key and closes the tab in view (see app_menu.rs).
    if let Err(error) = app_menu::install(app.handle()) {
        eprintln!("[menu] install failed: {error}");
    }
    // Cmd+Q / AppleScript `quit` bypass both the window X's
    // CloseRequested and Tauri's ExitRequested on macOS; without
    // this hook one stray quit kills every live engine run with no
    // dialog (see quit_guard.rs).
    quit_guard::install(app.handle());
    // The pet is a separate transparent native window. It is created
    // only when the persisted setting is enabled; the default is off.
    pet_overlay::init(app.handle());
}

fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if window.label() != "main" {
        return;
    }
    // Keep the webview and its sessions alive, even before React mounts.
    // Explicit quits use destroy(), which bypasses CloseRequested.
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        api.prevent_close();
        #[cfg(any(windows, target_os = "linux"))]
        let can_hide = tray::available(window.app_handle());
        #[cfg(not(any(windows, target_os = "linux")))]
        let can_hide = cfg!(target_os = "macos");
        if can_hide {
            match window.hide() {
                Ok(()) => return,
                Err(error) => eprintln!("[window] failed to hide main window: {error}"),
            }
        }
        // No usable tray (including during startup): keep a taskbar entry.
        if let Err(error) = window.minimize() {
            eprintln!("[window] failed to minimize main window: {error}");
        }
        return;
    }
    if let tauri::WindowEvent::Destroyed = event {
        // The main window must destroy the secondary window before exit.
        if let Some(pet) = window.app_handle().get_webview_window("pet-overlay") {
            let _ = pet.destroy();
        }
        if let Some(state) = window.try_state::<AppState>() {
            state.processes.kill_all();
            state.dsh_host.kill_spawned();
            state.opencode_server.kill_spawned();
            state.omp_daemon.kill_spawned();
            plugin_caps::kill_all_tracked_children();
            tauri::async_runtime::block_on(terminal::kill_all(&state.terminals));
            computer_use::disarm_esc(&window.app_handle());
            cu_overlay::shutdown();
        }
    }
}

fn on_app_event(app: &tauri::AppHandle, event: tauri::RunEvent) {
    // A visible pet or cursor overlay doesn't mean the main window is visible.
    #[cfg(target_os = "macos")]
    if matches!(event, tauri::RunEvent::Reopen { .. }) {
        single_instance::show_main_window(app);
    }
    if matches!(event, tauri::RunEvent::Exit) {
        // macOS 空闲时的 ⌘Q / 程序坞退出不经过窗口的 CloseRequested /
        // Destroyed（见 quit_guard.rs），只走到这里：兜底落盘最后一次窗口
        // 变化。其余平台窗口关闭时已 flush，这里重复写同一份快照，无害。
        window_state::flush();
        slash_commands::snapshot::flush();
        if let Some(metrics) = app.try_state::<metrics::MetricsState>() {
            metrics.stop();
        }
        if let Some(watcher) = app.try_state::<history::codex_titles::TitleWatcher>() {
            watcher.stop();
        }
    }
}

/// Probe the user's login+interactive shell for its PATH and install it into
/// this process. `-l` sources .zprofile (homebrew), `-i` sources .zshrc
/// (nvm/volta/npm-global). No-op on failure: detection simply falls back to
/// the inherited PATH.
///
/// Interactive rc files can block on network fetches or keychain prompts, so
/// the probe is capped at 3s — a hung login shell must never stall startup.
#[cfg(unix)]
fn adopt_login_shell_path() {
    const MARKER: &str = "__OMP_GUI_PATH__";
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());
    let script = format!("echo '{MARKER}'\"$PATH\"");
    let Ok(mut child) = std::process::Command::new(&shell)
        .args(["-l", "-i", "-c", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        return;
    };
    // read_to_string ends at pipe EOF, i.e. exactly when the shell exits
    // (rc files backgrounding nothing sane). A helper thread keeps the read
    // off this startup path so the timeout below stays in charge.
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        let _ = tx.send(out);
    });
    let Ok(stdout) = rx.recv_timeout(TIMEOUT) else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    if !child.wait().map(|s| s.success()).unwrap_or(false) {
        return;
    }
    // Shell rc files may print noise; only the marked line is authoritative.
    for line in stdout.lines().rev() {
        if let Some(path) = line.trim().strip_prefix(MARKER) {
            if !path.is_empty() {
                std::env::set_var("PATH", path);
            }
            return;
        }
    }
}

#[cfg(not(unix))]
fn adopt_login_shell_path() {}
