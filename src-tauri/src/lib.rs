pub mod agent_catalog;
pub mod app_info;
pub mod app_menu;
pub mod bots;
pub mod baidu_tongji;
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
pub mod settings;
pub mod single_instance;
pub mod scoped_asset;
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

    // 单实例必须注册为第一个插件（官方要求）：插件按注册顺序执行，第二个进程
    // 要在其它插件的 setup 与建窗之前就被识别并退出，否则它会照常开一个窗口。
    // 它对本实例的开销只是建一个隐藏的消息窗口与命名互斥量。
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(single_instance::activate_main_window));

    plugins::asset_protocol::register(preview_protocol::register(scoped_asset::register(
        builder,
    )))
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
            if let Err(error) = db::import_legacy_workspaces_once(&db) {
                // Import failure must never block startup; the sidebar simply
                // starts empty and the user adds workspaces by hand.
                eprintln!("[db] legacy workspace import failed: {error}");
            }

            if let Err(error) = settings::import_legacy_groups_once(&db) {
                // Same non-fatal rule: groups stay unassigned and the user can
                // redo them in Settings → 工作区.
                eprintln!("[settings] legacy group import failed: {error}");
            }

            if let Err(error) = bots::import_legacy_app_agents_once(&db) {
                // Same non-fatal rule: the `#` picker simply starts empty.
                eprintln!("[bots] legacy agent import failed: {error}");
            }
            // v1 agents.json → bots/<id>/ (idempotent, keeps a .bak). Runs
            // after the legacy-app import so both sources land in one pass.
            match bots::migrate_agents_once(&db) {
                Ok(0) => {}
                Ok(count) => eprintln!("[bots] migrated {count} agent(s) to bots"),
                Err(error) => eprintln!("[bots] agent→bot migration failed: {error}"),
            }
            if let Err(error) = prompts::import_legacy_prompts_once(&db) {
                // Same non-fatal rule: the `!` picker simply starts empty.
                eprintln!("[prompts] legacy prompt import failed: {error}");
            }
            // files.rs commands inject State<'_, Arc<db::Db>> for workspace
            // confinement, so the Arc itself must be managed alongside.
            app.manage(Arc::clone(&db));
            let emitters = event_sink::BroadcastEmit::new(Arc::new(app.handle().clone()));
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
                omp_daemon: std::sync::Arc::new(
                    engine::omp_daemon::OmpDaemonState::default(),
                ),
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
            app.manage(history::codex_titles::watch(scan_db.clone(), scan_sink.clone()));
            history::scanner::spawn_scan(scan_db, scan_sink);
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
                            Ok(info) => println!("[web] autostart: {}", info.url),
                            Err(error) => eprintln!("[web] autostart failed: {error}"),
                        }
                    }
                });
            }
            // Dev convenience: `CCGUI_WEB_AUTOSTART=1 pnpm dev` starts the LAN
            // bridge at launch and prints the URL, so the web build can be
            // exercised without clicking the settings toggle.
            #[cfg(debug_assertions)]
            if std::env::var_os("CCGUI_WEB_AUTOSTART").is_some() {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    match web::web_access_start(handle).await {
                        Ok(info) => println!("[web] dev autostart: {}", info.url),
                        Err(error) => eprintln!("[web] autostart failed: {error}"),
                    }
                });
            }
            // 窗口在 setup 末尾创建（tauri.conf.json 不再声明 windows），这样能按持久化
            // 设置决定装饰：Windows 支持 "integrated"（默认：无装饰窗口 + 阴影，
            // 顶部融合为单行导航栏，右侧 Win11 风格窗口按钮）、"mac"（无装饰 + 仿 mac
            // 左侧三色按钮）与 "native"（系统原生标题栏）；macOS 保持 Overlay + 系统
            // 原生红绿灯（与原配置一致）。放在 manage(state) 之后：窗口一开始加载前端
            // 就会 invoke 命令，状态必须已经就位。设置改动需重启应用。
            #[cfg(target_os = "windows")]
            let settings = settings::read_settings().unwrap_or_default();
            // 窗口大小/位置/最大化/全屏跨启动记忆（issue #1381）。窗口以隐藏
            // 状态建出来，几何与状态先应用再 show，避免先闪默认尺寸。
            let (window_restore, saved_window) = window_state::restore_plan(app.handle());
            let mut window_builder = tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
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
                let titlebar = settings::applied_titlebar(&settings.titlebar);
                // 每次加载主窗口都使用建窗时的样式，偏好改动只影响下次启动。
                window_builder = window_builder
                    .decorations(titlebar == "native")
                    .initialization_script(format!(
                        "Object.defineProperty(window, '__CCGUI_APPLIED_TITLEBAR__', \
                         {{ value: '{titlebar}', writable: false, configurable: false }});"
                    ));
                if titlebar != "native" {
                    // 无装饰窗口默认没有 DWM 阴影；打开它保住阴影（也让四边缩放走原生路径）。
                    window_builder = window_builder.shadow(true);
                }
            }
            let main_window = window_builder
                .build()
                .expect("failed to create main window");
            if let Err(error) =
                window_state::apply_and_track(&main_window, &window_restore, saved_window)
            {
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
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Destroyed = event {
                // The pet is a secondary window.  It must not run the main
                // window's process/terminal teardown, and the main window
                // must destroy it before the app can exit.
                if window.label() != "main" {
                    return;
                }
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
        })
        .invoke_handler(tauri::generate_handler![
            app_info::host_app_version,
            // 窗口
            settings::restart_app,
            // config
            config::get_cli_config,
            config::upsert_provider,
            config::delete_provider,
            config::set_current_provider,
            provider_files::provider_file_paths,
            provider_files::official_config_read,
            provider_files::official_config_write,
            config::reorder_providers,
            config::set_engine_enabled,
            // in-app browser tabs (child webviews)
            browser::browser_create,
            browser::browser_close,
            browser::browser_navigate,
            browser::browser_set_bounds,
            browser::browser_set_visible,
            browser::browser_go_back,
            browser::browser_go_forward,
            browser::browser_reload,
            browser::browser_current_url,
            // cc-switch interop
            cc_switch::check_cc_switch,
            cc_switch::dismiss_cc_switch,
            cc_switch::import_cc_switch,
            cc_switch::import_cc_switch_from_path,
            provider_models::fetch_provider_models,
            // settings
            settings::get_app_settings,
            settings::update_app_settings,
            settings::set_workspace_default_engine,
            workspace_extensions::prepare_pi_workspace_trust,
            workspace_extensions::get_pi_workspace_trust,
            workspace_extensions::set_pi_workspace_trust,
            workspace_extensions::get_omp_workspace_extensions,
            workspace_extensions::set_omp_workspace_extensions,
            settings::set_window_theme,
            // uploaded font files (设置 → 外观 字体行)
            fonts::read_font_file,
            // desktop pet
            pets::pet_list,
            pets::pet_import,
            pets::pet_remove,
            pets::pet_get_package,
            pet_overlay::pet_set_visible,
            pet_overlay::pet_set_scale,
            pet_overlay::pet_set_state,
            pet_overlay::pet_save_position,
            // updater
            updater::fetch_latest_release_info,
            // plugins
            plugins::plugin_list,
            plugins::plugin_install_from_path,
            plugins::plugin_uninstall,
            plugins::plugin_set_enabled,
            plugins::plugin_quarantine,
            plugins::plugin_read_artwork,
            plugins::plugin_read_file,
            plugins::plugin_storage_get,
            plugins::plugin_storage_set,
            plugins::plugin_storage_delete,
            plugins::storage::plugin_document_storage_get_location,
            plugins::storage::plugin_document_storage_select_location,
            plugins::storage::plugin_document_storage_read_text,
            plugins::storage::plugin_document_storage_write_text_atomic,
            plugins::storage::plugin_document_storage_remove,
            plugins::storage::plugin_document_storage_list,
            plugins::assets::plugin_asset_grant_directory,
            plugins::assets::plugin_asset_grant_file,
            plugins::assets::plugin_asset_list_directories,
            plugins::assets::plugin_asset_revoke_directory,
            plugins::assets::plugin_reveal_path,
            db::workspace_metadata,
            history::reader::record_accepted_internal_frame,
            history::reader::record_accepted_internal_frames,
            // narrow host capabilities exposed through PluginContext
            plugin_host::plugin_window_state,
            plugin_host::plugin_window_set_normal_bounds,
            plugin_host::plugin_window_sample_wechat,
            plugin_host::plugin_list_engines,
            plugin_host::plugin_list_engine_models,
            plugin_host::plugin_model_catalog,
            // Usage statistics & subscription limits (plugin usage.read / limits.read)
            plugin_usage::plugin_usage_query,
            plugin_usage::plugin_usage_sources,
            plugin_usage::plugin_usage_refresh,
            plugin_usage::plugin_usage_rescan,
            plugin_usage::plugin_usage_prices,
            plugin_usage::plugin_usage_update_prices,
            plugin_usage::plugin_limits_get,
            usage_limits::consent::cli_credential_consent_get,
            usage_limits::consent::cli_credential_consent_set,
            usage_limits::consent::cli_credential_sources,
            // plugin marketplace (Phase 3, plan §6)
            plugins::market::plugin_fetch_index,
            plugins::market::plugin_fetch_featured,
            plugins::market::plugin_fetch_market_readme,
            plugins::market::plugin_install_from_marketplace,
            plugins::market::plugin_check_updates,
            // engine
            engine::send_message,
            engine::interrupt_session,
            engine::prewarm_omp_session,
            engine::close_omp_session,
            engine::run_activity,
            engine::close_idle_codebuddy,
            engine::live_runs,
            engine::answer_question,
            engine::respond_plan_review,
            engine::list_plan_reviews,
            engine::list_pending_plan_reviews,
            engine::list_engines,
            engine::models::list_engine_models,
            engine::pi_family_auth::pi_family_auth_list,
            engine::pi_family_auth::pi_family_auth_set_api_key,
            engine::pi_family_auth::pi_family_auth_delete_credential,
            engine::pi_family_auth::pi_family_models_config_read,
            engine::pi_family_auth::pi_family_models_config_write,
            engine::images::save_pasted_image,
            engine::images::import_attachments,
            // clipboard file lists (paste of Finder/Explorer copies, and the
            // file tree's Copy/Paste round trip)
            clipboard::clipboard_file_snapshot,
            clipboard::clipboard_change_count,
            clipboard::clipboard_set_file_paths,
            // computer use
            computer_use::computer_use_permission_status,
            computer_use::computer_use_open_permission_settings,
            computer_use::computer_use_set_active,
            // MCP inventory (设置 → 能力扩展 → MCP); desktop-only — the
            // web bridge intentionally does not dispatch these.
            mcp::mcp_inventory,
            mcp::mcp_set_enabled,
            mcp::mcp_set_launch_mode,
            mcp::mcp_get_raw_entry,
            mcp::mcp_create_entry,
            mcp::mcp_update_entry,
            mcp::mcp_delete_entry,
            mcp::probe::mcp_probe,
            mcp::probe::mcp_probe_plan,
            // skills hub (设置 → 能力扩展 → Skills)
            skills_hub::skills_hub_query,
            skills_hub::skills_hub_mutate,
            // history
            history::reader::list_sessions,
            history::reader::list_archived_sessions,
            history::reader::archive_session,
            history::reader::restore_session,
            history::reader::load_session_page,
            history::reader::load_session_image,
            history::reader::load_remote_session_page,
            history::edit::read_session_file,
            history::edit::write_session_file,
            history::edit::open_session_file_in_default_editor,
            history::search::search_messages,
            history::reader::delete_session,
            history::reader::delete_remote_session,
            history::reader::pin_session,
            history::reader::rename_session,
            // 会话分叉：解析分叉点、分配新 id，并**当场**写出继承过来的前缀转录本、登记 `sessions` 行（点击即落盘，不分两次做）
            engine::fork::fork_session,
            history::reader::remember_session_model,
            history::reader::remember_session_effort,
            history::reader::remember_session_provider,
            history::reader::rescan_sessions,
            history::reader::list_workspaces,
            history::reader::add_workspace,
            history::reader::reorder_workspaces,
            history::reader::set_workspace_pinned,
            history::reader::remove_workspace,
            history::reader::set_workspace_group,
            // files
            files::list_dir,
            files::read_file,
            // HTML preview roots (desktop only; same boundary as read_file)
            preview_protocol::preview_open,
            files::write_file,
            files::create_dir,
            files::rename_item,
            files::trash_item,
            files::duplicate_item,
            files::paste_item,
            files::paste_clipboard_items,
            files::create_file,
            files::search_text,
            files::list_file_index,
            // composer `/` slash-command picker
            slash_commands::list_slash_commands,
            // bundled plugin-development skill (created via the plugin hub's
            // 创建插件 entry; idempotent per-engine install)
            creator_skill::creator_skill_install,
            // agents & prompts (composer `#`/`!` pickers)
            bots::bot_list,
            bots::bot_create,
            bots::bot_update,
            bots::bot_delete,
            bots::bot_duplicate,
            // 记忆（设置 → 智能体 → 记忆页签）
            memory::commands::memory_list,
            memory::commands::memory_add,
            memory::commands::memory_update,
            memory::commands::memory_remove,
            memory::commands::memory_clear,
            memory::commands::memory_pending_approve,
            memory::commands::memory_pending_reject,
            memory::commands::memory_review,
            // built-in agent catalog (agency-agents pack)
            agent_catalog::list_built_in_agents,
            agent_catalog::set_built_in_agent_enabled,
            agent_catalog::set_built_in_agent_division_enabled,
            agent_catalog::get_built_in_agent_prompt,
            agent_catalog::resolve_enabled_built_in_agent,
            prompts::prompts_list,
            prompts::prompts_dirs,
            prompts::prompts_create,
            prompts::prompts_update,
            prompts::prompts_delete,
            prompts::prompts_move,
            // On-demand directory grants (desktop-only — see grant_root).
            files::grant_scope,
            files::grant_root,
            files::list_granted_roots,
            files::revoke_granted_root,
            // git
            git::git_status,
            git::git_repository_summaries,
            git::git_workspace_owners,
            git::git_file_colors,
            git::git_tree_status,
            git::git_diff,
            git::git_diff_images,
            git::git_stage,
            git::git_unstage,
            git::git_discard,
            git::git_commit,
            git::git_push,
            git::git_pull,
            git::git_branches,
            git::git_checkout,
            git::git_create_branch,
            git::git_init,
            git_worktree::git_worktree_list,
            git_worktree::git_worktree_create,
            git_worktree::git_worktree_create_cancel,
            git_worktree::git_worktree_remove,
            git_worktree::git_branch_merged,
            git_worktree::git_resolve_pr,
            // open-app
            open_app::open_workspace_in,
            open_app::open_custom_program,
            open_app::get_program_icon,
            baidu_tongji::analytics_enabled_get,
            baidu_tongji::analytics_enabled_set,
            open_app::reveal_in_file_manager,
            open_app::browser::open_in_browser,
            // terminal
            terminal::terminal_host_info,
            terminal::terminal_open,
            terminal::terminal_write,
            terminal::terminal_resize,
            terminal::terminal_close,
            // metrics
            metrics::app_metrics,
            metrics::performance_diagnostics,
            metrics::performance_diagnostics_enabled,
            metrics::performance_diagnostics_set_enabled,
            // plugin capability egress (network:/exec: manifest grants)
            plugin_caps::plugin_http_request,
            plugin_caps::plugin_add_workspace,
            plugin_caps::plugin_exec_run,
            plugin_caps::plugin_exec_spawn,
            plugin_caps::plugin_exec_kill,
            plugin_caps::plugin_agent_start,
            plugin_caps::plugin_agent_interrupt,
            mission::mission_agent_start,
            mission::mission_agent_interrupt,
            translate::translate_text_start,
            translate::translate_text_interrupt,
            // web access
            web::web_access_start,
            web::web_access_stop,
            web::web_access_status,
            web::web_access_available_ips,
            web::web_access_rotate_token,
            // Device rows: the bridge already dispatched these for phones,
            // but the desktop page invokes them over IPC too — without this
            // registration its list silently stayed empty.
            web::web_devices,
            web::web_device_approve,
            web::web_device_rename,
            web::web_device_revoke,
            // Key rotation stays desktop-only: a phone rotating it would lock
            // every other device out.
            web::rotate_web_pair_key,
            web::remote_control_active,
            // MCP server: desktop only, never in web/dispatch.rs.
            mcp_server::mcp_server_status,
            mcp_server::mcp_server_set_enabled,
            mcp_server::mcp_server_rotate_token,
            mcp_server::mcp_server_reply,
            mcp_server::mcp_server_set_plugin_tools,
            relay::web_relay_start,
            relay::web_relay_stop,
            relay::web_relay_unattended_set,
            relay::web_relay_status,
            relay::relay_deploy_pack,
            relay::relay_deploy,
            // dsh host + managed-CLI lifecycle
            dsh_host::dsh_host_status,
            dsh_host::dsh_host_start,
            dsh_host::dsh_host_stop,
            cli_lifecycle::cli_version_status,
            cli_lifecycle::cli_update_plan,
            cli_lifecycle::cli_update,
            // baidu tongji (Linux-native transport; rejected elsewhere)
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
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
        });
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
