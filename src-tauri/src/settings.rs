use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Sidebar workspace group (工作区二级分类): an ordered named bucket that
/// workspaces are assigned into. Same shape as the legacy app's
/// `settings.json` `workspaceGroups` so imported groups round-trip
/// losslessly; the assignment itself lives on the workspace row (`group_id`
/// column, mirroring the legacy per-workspace `settings.groupId`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub sort_order: Option<i64>,
    /// Legacy "clone copies" target folder; the new app has no such feature,
    /// but the field is kept so imported groups survive a round-trip.
    #[serde(default)]
    pub copies_folder: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Windows 标题栏样式："native"（系统原生）| "mac"（仿 mac 自绘标题栏 +
    /// 三色按钮）。仅 Windows 生效；macOS 固定系统原生红绿灯（Overlay）。
    /// 窗口在启动时按此值创建，改动需重启应用。
    #[serde(default = "default_titlebar")]
    pub titlebar: String,
    /// Sidebar workspace groups, ordered by `sortOrder` (fallback: name).
    #[serde(default)]
    pub workspace_groups: Vec<WorkspaceGroup>,
    /// Workspace id -> user-chosen alias shown in the sidebar instead of the
    /// folder name; workspaces missing here display their directory name.
    #[serde(default)]
    pub workspace_aliases: HashMap<String, String>,
    #[serde(default)]
    pub workspace_default_engines: HashMap<String, String>,
    /// Ids of workspaces hidden from the sidebar into the collapsible
    /// 已归档 section; the record and its sessions stay intact.
    #[serde(default)]
    pub archived_workspaces: Vec<String>,
    /// Enabled built-in catalog agents (设置 → 智能体 内置目录 tab + composer
    /// `#` picker). Normalized by agent_catalog (sorted, deduped,
    /// `agency-agents:`-prefixed); unknown ids are inert.
    #[serde(default)]
    pub enabled_builtin_agent_ids: Vec<String>,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub default_models: HashMap<String, String>,
    /// Per-engine user-added custom model ids, merged into the chat model
    /// picker alongside the CLI's catalog (设置 → CLI → 自定义模型).
    #[serde(default)]
    pub custom_models: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub default_efforts: HashMap<String, String>,
    /// Per-app OMP OpenAI tier override; None preserves native CLI settings.
    #[serde(default)]
    pub omp_openai_service_tier: Option<String>,
    /// Per-app Codex Fast override (`service_tier`); None preserves ~/.codex.
    #[serde(default)]
    pub codex_service_tier: Option<String>,
    /// Codex config/session home (`CODEX_HOME`). None keeps ~/.codex, or a
    /// CODEX_HOME already present in the process environment at launch.
    #[serde(default)]
    pub codex_home: Option<String>,
    /// Require a pairing key before the bridge serves a browser (设置 → 远程
    /// 访问 → 启用授权). Off by default: on the LAN the token URL is enough.
    #[serde(default)]
    pub web_auth_enabled: bool,
    /// 8-character pairing key, generated when the switch is turned on.
    #[serde(default)]
    pub web_auth_key: Option<String>,
    /// Worker base URL for the outbound relay (设置 → 远程访问 → 外网访问),
    /// e.g. https://ccgui-relay.<account>.workers.dev.
    #[serde(default)]
    pub web_relay_url: Option<String>,
    /// Shared key the relay worker checks.
    #[serde(default)]
    pub web_relay_key: Option<String>,
    /// 无人值守 switch (设置 → 远程访问 → 外网访问). When on, the relay dials the
    /// stored address at launch and keeps redialing — the machine stays
    /// reachable with nobody at the desk. Off (the default) means the relay
    /// switch itself is session-only: the user turns it on by hand after every
    /// launch. Off/absent ⇒ false.
    #[serde(default)]
    pub web_relay_unattended: Option<bool>,
    // The relay on/off position is deliberately NOT a setting: the switch is
    // session-only, so every launch starts with the tunnel off and the user
    // turns it on again unless 无人值守 asked for the autostart above. Redials
    // while the tunnel is running are unconditional — they are not gated on
    // 无人值守.

    /// LAN web access auto-start switch (设置 → 远程访问 → 内网访问: 随应用自动开启).
    /// Some(true) starts the LAN bridge at application launch.
    #[serde(default)]
    pub web_access_auto_start: Option<bool>,
    /// LAN web access fixed port (设置 → 远程访问 → 内网访问: 服务端口).
    /// None or Some(0) binds a random ephemeral port.
    #[serde(default)]
    pub web_access_port: Option<u16>,
    /// LAN web access fixed auth token (设置 → 远程访问 → 内网访问: 访问凭证).
    /// If None, a token is generated at first start and persisted.
    #[serde(default)]
    pub web_access_token: Option<String>,
    /// 设置 → 关于 → 使用统计: the launch page-view beacon (baidu_tongji.rs).
    /// None = on. Written only by `analytics_enabled_set`; a full-object
    /// update that leaves it unset keeps the stored choice.
    #[serde(default)]
    pub analytics_enabled: Option<bool>,
    /// Max sessions shown per workspace in the sidebar before collapsing
    /// behind a "show more" row.
    #[serde(default = "default_sidebar_thread_limit")]
    pub sidebar_thread_limit: u32,
    /// UI font: empty/system = bundled default, "custom" = uploaded font_file,
    /// otherwise a CSS font-family list (resolved on the frontend).
    #[serde(default)]
    pub font_family: String,
    /// Absolute path of the uploaded UI font file; only read while
    /// `font_family == "custom"` (the frontend registers it as a FontFace).
    #[serde(default)]
    pub font_file: String,
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: u32,
    #[serde(default = "default_content_font_size")]
    pub content_font_size: u32,
    #[serde(default = "default_code_font_size")]
    pub code_font_size: u32,
    #[serde(default = "default_ui_font_weight")]
    pub ui_font_weight: String,
    /// Code font for chat, editors, diffs and terminal; same semantics as font_family.
    #[serde(default)]
    pub code_font_family: String,
    /// Absolute path of the uploaded code font file (same contract as
    /// `font_file`, for the code row).
    #[serde(default)]
    pub code_font_file: String,
    /// Composer send gesture: "enter" (Enter sends, Shift+Enter newline) or
    /// "cmdEnter" (Cmd/Ctrl+Enter sends, Enter newline).
    #[serde(default = "default_composer_send_shortcut")]
    pub composer_send_shortcut: String,
    /// Keyboard shortcuts (快捷键), format "cmd+ctrl+alt+shift+key" lowercase;
    /// None = unbound. Defaults mirror src/features/shortcuts/actions.ts.
    #[serde(default = "default_new_session_shortcut")]
    pub new_session_shortcut: Option<String>,
    /// None = platform default (mac ctrl+c, win ctrl+shift+c), resolved
    /// frontend-side via getDefaultInterruptShortcut().
    #[serde(default)]
    pub interrupt_shortcut: Option<String>,
    #[serde(default = "default_command_palette_shortcut")]
    pub command_palette_shortcut: Option<String>,
    #[serde(default = "default_sidebar_search_shortcut")]
    pub sidebar_search_shortcut: Option<String>,
    #[serde(default = "default_chat_search_shortcut")]
    pub chat_search_shortcut: Option<String>,
    #[serde(default = "default_close_tab_shortcut")]
    pub close_tab_shortcut: Option<String>,
    #[serde(default = "default_toggle_terminal_shortcut")]
    pub toggle_terminal_shortcut: Option<String>,
    #[serde(default = "default_toggle_sidebar_shortcut")]
    pub toggle_sidebar_shortcut: Option<String>,
    #[serde(default = "default_toggle_side_panel_shortcut")]
    pub toggle_side_panel_shortcut: Option<String>,
    #[serde(default = "default_save_file_shortcut")]
    pub save_file_shortcut: Option<String>,
    #[serde(default = "default_open_settings_shortcut")]
    pub open_settings_shortcut: Option<String>,
    #[serde(default = "default_increase_ui_scale_shortcut")]
    pub increase_ui_scale_shortcut: Option<String>,
    #[serde(default = "default_decrease_ui_scale_shortcut")]
    pub decrease_ui_scale_shortcut: Option<String>,
    #[serde(default = "default_reset_ui_scale_shortcut")]
    pub reset_ui_scale_shortcut: Option<String>,
    /// Thinking-process row behavior once its thinking stream settles:
    /// None/Some(true) = auto-fold (default), Some(false) = stay expanded
    /// until the user folds it (设置 → 通用 → 行为 → 思考过程).
    #[serde(default)]
    pub thinking_auto_collapse: Option<bool>,
    /// Fold thinking from its first token, without hiding tools.
    #[serde(default)]
    pub thinking_default_collapsed: Option<bool>,
    /// Always show per-reply metadata (time · duration · usage · model · effort)
    /// under completed assistant replies (设置 → 通用 → 行为 → 始终显示回复明细):
    /// None/Some(false) = hover to reveal (default), Some(true) = always visible.
    #[serde(default)]
    pub always_show_reply_details: Option<bool>,
    /// Notifications master switch (设置 → 通用 → 行为 → 系统通知): None/Some(true) = enabled (default).
    #[serde(default)]
    pub notifications_enabled: Option<bool>,
    /// Play the Windows system notification sound. Defaults to off.
    #[serde(default)]
    pub notification_sound_enabled: Option<bool>,
    /// Notify on conversation turn complete: None/Some(true) = enabled (default).
    #[serde(default)]
    pub notify_on_completion: Option<bool>,
    /// Notify on interactive questions/permission/plan review: None/Some(true) = enabled (default).
    #[serde(default)]
    pub notify_on_question: Option<bool>,
    /// Notify when conversation is interrupted: None/Some(true) = enabled (default).
    #[serde(default)]
    pub notify_on_interrupted: Option<bool>,
    /// Notify when conversation encounters an error: None/Some(true) = enabled (default).
    #[serde(default)]
    pub notify_on_error: Option<bool>,
    /// Only notify when the window/session is in background: None/Some(true) = enabled (default).
    #[serde(default)]
    pub notify_when_unfocused_only: Option<bool>,
    /// Chat content column width (设置 → 通用 → 外观 → 宽幕布): None/Some(false)
    /// = the default centered column, Some(true) = the timeline, composer and
    /// docks fill their pane (only the 16px gutter stays).
    #[serde(default)]
    pub chat_wide_layout: Option<bool>,
    /// File tree entries Git ignores (设置 → 通用 → 行为): None/Some(false) =
    /// listed, drawn faded; Some(true) = hidden from the tree.
    #[serde(default)]
    pub file_tree_hide_ignored: Option<bool>,
    /// Beta entry points (设置 → 其他 → 内测功能): feature id -> enabled.
    /// Empty/missing = the entry stays hidden; every id is off by default.
    #[serde(default)]
    pub beta_features: HashMap<String, bool>,
    /// MCP 条目的启动方式（mcp/launch.rs）：键 = 条目 id（项目作用域再加
    /// `<工作区>|` 前缀），值 = `"onDemand"`。缺省即随会话启动。
    #[serde(default)]
    pub mcp_launch_modes: HashMap<String, String>,
    /// Terminal shell override; None/empty = auto-detect from $SHELL/COMSPEC.
    /// Validated with the same spawn-target rules as bin overrides.
    #[serde(default)]
    pub terminal_shell_path: Option<String>,
    /// DeepSeek Harness host address; None/empty = 127.0.0.1.
    #[serde(default)]
    pub dsh_host: Option<String>,
    /// DeepSeek Harness host port; None/0 = 3080.
    #[serde(default)]
    pub dsh_port: Option<u16>,
    /// Auto-start the DSH host at app launch; None = on (`!= Some(false)`).
    #[serde(default)]
    pub dsh_auto_start: Option<bool>,
    /// Global network proxy switch; applied to this process's env so spawned
    /// children (engine CLIs, terminals, dsh host) inherit it.
    #[serde(default)]
    pub system_proxy_enabled: bool,
    /// Proxy URL (http/https/socks5); None/empty = unset.
    #[serde(default)]
    pub system_proxy_url: Option<String>,
    /// Whether the always-on-top desktop pet is visible at startup.
    #[serde(default)]
    pub pet_enabled: bool,
    /// Selected pet package id.
    #[serde(default = "default_pet_id")]
    pub pet_id: String,
    /// Display scale of the pet overlay; changed by right-clicking the pet.
    #[serde(default = "default_pet_scale")]
    pub pet_scale: f64,
    /// Last screen position of the pet overlay, in logical desktop pixels.
    #[serde(default)]
    pub pet_position: Option<PetPosition>,
    /// Per-engine binary overrides. flatten keeps the legacy flat shape
    /// (`"claudeBin": …`) the frontend depends on; keys stay camelCase and
    /// unknown extra fields round-trip untouched.
    #[serde(flatten)]
    pub bin_overrides: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PetPosition {
    pub x: f64,
    pub y: f64,
}

fn default_theme() -> String {
    "system".to_string()
}
fn default_titlebar() -> String {
    "native".to_string()
}
fn default_ui_font_size() -> u32 {
    16
}

fn default_content_font_size() -> u32 {
    14
}

fn default_code_font_size() -> u32 {
    13
}

fn default_ui_font_weight() -> String {
    "standard".to_string()
}

fn default_sidebar_thread_limit() -> u32 {
    5
}

fn default_composer_send_shortcut() -> String {
    "enter".to_string()
}

fn default_new_session_shortcut() -> Option<String> {
    Some("cmd+n".to_string())
}
fn default_command_palette_shortcut() -> Option<String> {
    Some("cmd+k".to_string())
}
fn default_sidebar_search_shortcut() -> Option<String> {
    Some("cmd+l".to_string())
}
fn default_chat_search_shortcut() -> Option<String> {
    Some("cmd+f".to_string())
}
fn default_close_tab_shortcut() -> Option<String> {
    Some("cmd+w".to_string())
}
fn default_toggle_terminal_shortcut() -> Option<String> {
    Some("cmd+j".to_string())
}
fn default_toggle_sidebar_shortcut() -> Option<String> {
    Some("cmd+b".to_string())
}
fn default_toggle_side_panel_shortcut() -> Option<String> {
    Some("cmd+shift+e".to_string())
}
fn default_save_file_shortcut() -> Option<String> {
    Some("cmd+s".to_string())
}
fn default_open_settings_shortcut() -> Option<String> {
    Some("cmd+,".to_string())
}
fn default_increase_ui_scale_shortcut() -> Option<String> {
    Some("cmd+=".to_string())
}
fn default_decrease_ui_scale_shortcut() -> Option<String> {
    Some("cmd+-".to_string())
}
fn default_reset_ui_scale_shortcut() -> Option<String> {
    Some("cmd+0".to_string())
}

fn default_language() -> String {
    "zh".to_string()
}

fn default_pet_id() -> String {
    String::new()
}

fn default_pet_scale() -> f64 {
    1.0
}

/// Migrate settings written by the earlier built-in-pet implementation.
/// Only packages under the user pet directory are valid now; a stale bundled
/// id must not make startup create a transparent overlay that can never load.
fn normalize_pet_settings(settings: &mut AppSettings) {
    if !settings.pet_scale.is_finite() {
        settings.pet_scale = default_pet_scale();
    } else {
        settings.pet_scale = settings.pet_scale.clamp(0.5, 1.5);
    }
    let id = settings.pet_id.trim().to_string();
    if id.is_empty() {
        settings.pet_id.clear();
        settings.pet_enabled = false;
        return;
    }
    // Validate the id with the same rule the pet loader enforces: a raw
    // is_dir check would follow ".." segments in hand-edited settings and
    // leave pet_enabled=true behind a window that can never load a package.
    if !crate::pets::valid_id(&id) {
        settings.pet_id.clear();
        settings.pet_enabled = false;
        return;
    }
    let imported = crate::paths::app_home().join("pets").join(&id);
    if !imported.is_dir() {
        settings.pet_id.clear();
        settings.pet_enabled = false;
    } else {
        settings.pet_id = id;
    }
}

/// Random 8-character pairing key: no vowels and no look-alikes, so it can
/// be read out loud and typed on a phone without ambiguity.
pub fn generate_pair_key() -> String {
    const ALPHABET: &[u8] = b"23456789BCDFGHJKLMNPQRSTVWXZ";
    let mut out = String::with_capacity(8);
    for _ in 0..8 {
        out.push(ALPHABET[uuid::Uuid::new_v4().as_bytes()[0] as usize % ALPHABET.len()] as char);
    }
    out
}

impl Default for AppSettings {
    fn default() -> Self {
        let mut default_efforts = HashMap::new();
        // 为所有引擎设置默认推理强度为 "medium"
        for engine in &[
            "claude", "pi", "omp", "agy", "codex", "grok", "opencode", "kimi", "dsh", "qoder",
            "qoder-cn", "minimax", "codebuddy",
        ] {
            default_efforts.insert(engine.to_string(), "medium".to_string());
        }

        Self {
            theme: default_theme(),
            titlebar: default_titlebar(),
            workspace_groups: Vec::new(),
            workspace_aliases: HashMap::new(),
            workspace_default_engines: HashMap::new(),
            archived_workspaces: Vec::new(),
            enabled_builtin_agent_ids: Vec::new(),
            web_auth_enabled: false,
            web_auth_key: None,
            web_relay_url: None,
            web_relay_key: None,
            web_relay_unattended: None,
            web_access_auto_start: None,
            web_access_port: None,
            web_access_token: None,
            analytics_enabled: None,
            language: default_language(),
            default_models: HashMap::new(),
            custom_models: HashMap::new(),
            default_efforts,
            omp_openai_service_tier: None,
            codex_service_tier: None,
            codex_home: None,
            sidebar_thread_limit: default_sidebar_thread_limit(),
            font_family: String::new(),
            font_file: String::new(),
            ui_font_size: default_ui_font_size(),
            content_font_size: default_content_font_size(),
            code_font_size: default_code_font_size(),
            ui_font_weight: default_ui_font_weight(),
            code_font_family: String::new(),
            code_font_file: String::new(),
            composer_send_shortcut: default_composer_send_shortcut(),
            new_session_shortcut: default_new_session_shortcut(),
            interrupt_shortcut: None,
            command_palette_shortcut: default_command_palette_shortcut(),
            sidebar_search_shortcut: default_sidebar_search_shortcut(),
            chat_search_shortcut: default_chat_search_shortcut(),
            close_tab_shortcut: default_close_tab_shortcut(),
            toggle_terminal_shortcut: default_toggle_terminal_shortcut(),
            toggle_sidebar_shortcut: default_toggle_sidebar_shortcut(),
            toggle_side_panel_shortcut: default_toggle_side_panel_shortcut(),
            save_file_shortcut: default_save_file_shortcut(),
            open_settings_shortcut: default_open_settings_shortcut(),
            increase_ui_scale_shortcut: default_increase_ui_scale_shortcut(),
            decrease_ui_scale_shortcut: default_decrease_ui_scale_shortcut(),
            reset_ui_scale_shortcut: default_reset_ui_scale_shortcut(),
            thinking_auto_collapse: None,
            thinking_default_collapsed: None,
            always_show_reply_details: None,
            notifications_enabled: None,
            notification_sound_enabled: None,
            notify_on_completion: None,
            notify_on_question: None,
            notify_on_interrupted: None,
            notify_on_error: None,
            notify_when_unfocused_only: None,
            chat_wide_layout: None,
            file_tree_hide_ignored: None,
            beta_features: HashMap::new(),
            mcp_launch_modes: HashMap::new(),
            terminal_shell_path: None,
            dsh_host: None,
            dsh_port: None,
            dsh_auto_start: None,
            system_proxy_enabled: false,
            system_proxy_url: None,
            pet_enabled: false,
            pet_id: default_pet_id(),
            pet_scale: default_pet_scale(),
            pet_position: None,
            bin_overrides: HashMap::new(),
        }
    }
}

impl AppSettings {
    pub fn bin_override(&self, engine: &str) -> Option<&str> {
        self.bin_overrides
            .get(&bin_override_key(engine))
            .and_then(Value::as_str)
    }
}

/// Settings key for an engine's bin override: `{engine}Bin` in camelCase,
/// so hyphenated engine ids read the key the frontend actually writes
/// ("qoder-cn" → `qoderCnBin`, not `qoder-cnBin`).
fn bin_override_key(engine: &str) -> String {
    let mut key = String::with_capacity(engine.len() + 3);
    let mut uppercase_next = false;
    for ch in engine.chars() {
        if ch == '-' {
            uppercase_next = true;
        } else if std::mem::take(&mut uppercase_next) {
            key.extend(ch.to_uppercase());
        } else {
            key.push(ch);
        }
    }
    key.push_str("Bin");
    key
}

/// A bin override is a spawn target, so it must be a stable absolute path —
/// canonicalizable and outside temp dirs (a redirected /tmp path is the
/// classic local privilege-escalation plant).
pub(crate) fn validate_bin_override(value: &str) -> Result<std::path::PathBuf, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("empty path".to_string());
    }
    let path = std::path::PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err(format!("{trimmed}: not an absolute path"));
    }
    let canonical = std::fs::canonicalize(&path)
        .map_err(|e| format!("{}: cannot resolve ({e})", path.display()))?;
    if !canonical.is_file() {
        return Err(format!("{}: not a file", path.display()));
    }
    reject_temp_root(&canonical, "binaries")?;
    Ok(canonical)
}

const TEMP_ROOTS: &[&str] = &[
    "/tmp",
    "/var/folders",
    "/private/tmp",
    "/private/var/folders",
];

fn reject_temp_root(path: &std::path::Path, kind: &str) -> Result<(), String> {
    for root in TEMP_ROOTS {
        if path.starts_with(root) {
            return Err(format!(
                "{}: {kind} under {root} are not allowed",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Codex home override: absolute directory (may not exist yet). `~` is
/// expanded. Same temp-dir refusal as bin overrides.
fn validate_home_override(value: &str) -> Result<std::path::PathBuf, String> {
    let expanded = crate::open_app::expand_user_path(value.trim())?;
    if !expanded.is_absolute() {
        return Err(format!("{}: not an absolute path", expanded.display()));
    }
    if expanded.exists() && !expanded.is_dir() {
        return Err(format!("{}: not a directory", expanded.display()));
    }
    let check = if expanded.exists() {
        std::fs::canonicalize(&expanded).unwrap_or_else(|_| expanded.clone())
    } else {
        expanded.clone()
    };
    reject_temp_root(&check, "homes")?;
    Ok(expanded)
}

/// Push `settings.codex_home` into this process's `CODEX_HOME` so every
/// existing `engine_home(Some("CODEX_HOME"), ".codex")` call site — official
/// config, history, skills, catalog probes, and spawned `codex` — sees the
/// same directory. Clearing the setting only unsets an env we previously
/// applied, so a launch-time `CODEX_HOME` survives.
pub(crate) fn apply_codex_home(settings: &AppSettings) {
    static APPLIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if let Some(home) = settings
        .codex_home
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(expanded) = validate_home_override(home) {
            std::env::set_var("CODEX_HOME", expanded);
            APPLIED.store(true, std::sync::atomic::Ordering::Relaxed);
            return;
        }
    }
    if APPLIED.swap(false, std::sync::atomic::Ordering::Relaxed) {
        std::env::remove_var("CODEX_HOME");
    }
}

/// Older clients preserved arbitrary extra keys. None of these fields proves
/// desktop consent, and forwarding them could re-enable them on downgrade.
pub(crate) fn discard_legacy_extension_settings(settings: &mut AppSettings) {
    for key in ["piWorkspaceExtensions", "piApprovedWorkspacePaths", "ompWorkspaceExtensions"] {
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

/// Write-then-rename so a crash mid-write never leaves a truncated file that
/// the next read would reject as corrupt.
///
/// Callers rewrite other CLIs' credential files (`~/.codex/auth.json`,
/// `~/.claude.json`) and our own secret-bearing files, so the result is
/// always owner-only (0600; an owner execute bit is kept) — never the umask
/// default, and a file an older build widened to 0644 is narrowed back. Every
/// caller writes user-private config or state; none is meant to be shared.
/// A symlink (dotfile managers) is written through instead of replaced with
/// a plain file, and staging uses a unique name so neither a real
/// `<stem>.tmp` sibling nor a concurrent writer is clobbered.
pub(crate) fn atomic_write(path: &std::path::Path, content: &str) -> Result<(), String> {
    let target = write_target(path)?;
    atomic_replace(&target, content)
}

pub(crate) fn atomic_replace(target: &std::path::Path, content: &str) -> Result<(), String> {
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        let owner_exec = std::fs::metadata(target)
            .map(|meta| meta.permissions().mode() & 0o100)
            .unwrap_or(0);
        0o600 | owner_exec
    };
    atomic_replace_with_mode(target, content, #[cfg(unix)] mode, None)
}

fn atomic_replace_with_mode(
    target: &std::path::Path,
    content: &str,
    #[cfg(unix)] mode: u32,
    existing: Option<&std::fs::Metadata>,
) -> Result<(), String> {
    let dir = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    // An export filename can already use the filesystem's full component limit.
    let tmp = dir.join(format!(".ccgui-write-{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = write_staged(&tmp, content, #[cfg(unix)] mode, existing).and_then(|()| {
        std::fs::rename(&tmp, target).map_err(|e| format!("rename {}: {e}", target.display()))
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(windows)]
fn staged_write_failure(tmp: &std::path::Path, file: std::fs::File, error: String) -> String {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
    };
    // A failure to reopen or identify the stage must not require another
    // pathname open to clean it up. Delete only through our exclusive writer.
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the writer and disposition remain live for the entire call.
    let removed = unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()), FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(), std::mem::size_of_val(&disposition) as u32,
        )
    };
    drop(file);
    match removed {
        Ok(()) => error,
        Err(e) => format!("{error}; remove partial export {}: {e}", tmp.display()),
    }
}

#[cfg(not(windows))]
fn staged_write_failure(tmp: &std::path::Path, file: std::fs::File, error: String) -> String {
    match crate::history::edit::same_export_file(tmp, &file) {
        Ok(true) => match std::fs::remove_file(tmp) {
            Ok(()) => error,
            Err(e) => format!("{error}; remove partial export {}: {e}", tmp.display()),
        },
        Ok(false) => format!("{error}; staging path changed, preserved {}", tmp.display()),
        Err(e) => format!("{error}; cannot verify partial export {}: {e}", tmp.display()),
    }
}

fn create_export_stage(tmp: &std::path::Path) -> Result<std::fs::File, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, WRITE_DAC};
        options.share_mode(0).access_mode((FILE_GENERIC_READ | FILE_GENERIC_WRITE | WRITE_DAC | DELETE).0);
    }
    options.open(tmp).map_err(|e| format!("write {}: {e}", tmp.display()))
}

fn write_export_staged(
    tmp: &std::path::Path,
    content: &str,
    existing: Option<&std::fs::File>,
) -> Result<std::fs::File, String> {
    use std::io::Write;
    let mut file = create_export_stage(tmp)?;
    let write = (|| {
        // Clear inherited ACLs before writing, then restore source permissions.
        crate::history::edit::secure_private_file(&file)?;
        file.write_all(content.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        if let Some(source) = existing {
            crate::history::edit::preserve_source_permissions(source, &file)?;
            #[cfg(windows)]
            crate::history::edit::preserve_backup_windows_dacl(source, &file)?;
        }
        file.sync_all().map_err(|e| format!("flush {}: {e}", tmp.display()))
    })();
    if let Err(error) = write {
        // A create_new failure never reaches here. Only clean up the file
        // we actually created if writing or permission preservation failed.
        return Err(staged_write_failure(tmp, file, error));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        // ReplaceFileW cannot open a replacement while any data handle is
        // live. Pin the same file ID before releasing our writer.
        let pin = (|| {
            let identity = std::fs::OpenOptions::new().access_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(tmp)
                .map_err(|e| format!("pin staged export {}: {e}", tmp.display()))?;
            let file_id = crate::history::edit::windows_file_identity;
            let pinned = file_id(&identity).map_err(|e| format!("inspect staged export: {e}"))?;
            let writer = file_id(&file).map_err(|e| format!("inspect export writer: {e}"))?;
            if pinned != writer {
                return Err(format!("The staged export changed during writing: {}", tmp.display()));
            }
            Ok(identity)
        })();
        pin.map_err(|error| staged_write_failure(tmp, file, error))
    }
    #[cfg(not(windows))]
    Ok(file)
}

/// The save dialog authorizes one target state. Recheck after staging; a new
/// target is published with hard_link's atomic no-overwrite semantics.
pub(crate) fn atomic_export_checked(
    target: &std::path::Path,
    content: &str,
    existing: Option<&std::fs::Metadata>,
    check: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    atomic_export_checked_inner(
        target,
        content,
        existing,
        check,
        None::<fn(&std::path::Path, &std::path::Path, &std::fs::Metadata, &str, &crate::history::edit::StagedExport) -> Result<(), crate::history::edit::ReplaceExistingError>>,
    )
}

#[cfg(test)]
fn atomic_export_checked_with_replace(
    target: &std::path::Path,
    content: &str,
    existing: Option<&std::fs::Metadata>,
    check: impl FnOnce() -> Result<(), String>,
    replace: impl FnOnce(&std::path::Path, &std::path::Path, &std::fs::Metadata, &str, &crate::history::edit::StagedExport)
        -> Result<(), crate::history::edit::ReplaceExistingError>,
) -> Result<(), String> {
    atomic_export_checked_inner(target, content, existing, check, Some(replace))
}

fn atomic_export_checked_inner(
    target: &std::path::Path,
    content: &str,
    existing: Option<&std::fs::Metadata>,
    check: impl FnOnce() -> Result<(), String>,
    replace: Option<impl FnOnce(&std::path::Path, &std::path::Path, &std::fs::Metadata, &str, &crate::history::edit::StagedExport)
        -> Result<(), crate::history::edit::ReplaceExistingError>>,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    // This digest is the contract for the bytes the caller asked to publish.
    // Compute it before creating a mutable staging pathname.
    let requested_hash = format!("{:x}", Sha256::digest(content.as_bytes()));
    let expected_hash = if existing.is_some() {
        Some(export_file_hash(target).map_err(|error| {
            match std::fs::symlink_metadata(target) {
                Err(metadata_error) if metadata_error.kind() == std::io::ErrorKind::NotFound => {
                    format!("The export target changed after selection; choose the destination again: {metadata_error}")
                }
                _ => error,
            }
        })?)
    } else {
        None
    };
    let tmp = target.parent().ok_or("Missing export directory")?
        .join(format!(".ccgui-write-{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut preserved_path = None;
    let mut recovery_record = None;
    let source = existing.map(|_| std::fs::File::open(target)
        .map_err(|e| format!("open export security metadata: {e}"))).transpose()?;
    #[cfg(target_os = "macos")]
    let expected_acl = source
        .as_ref()
        .map(crate::history::edit::macos_acl_snapshot_fd)
        .transpose()
        .map_err(|e| format!("read export security metadata ACL: {e}"))?;
    let staged = crate::history::edit::StagedExport {
        #[cfg(windows)]
        original_identity: source.as_ref().map(crate::history::edit::windows_file_identity)
            .transpose().map_err(|e| format!("inspect original export identity: {e}"))?,
        file: write_export_staged(&tmp, content, source.as_ref())?,
        sha256: requested_hash,
    };
    // After a Windows replacement the source becomes the rollback input.
    // ReplaceFileW requires that input to have no outstanding data handles.
    drop(source);
    let mut result = check().and_then(|()| {
        let staged = &staged;
        if let Some(expected_meta) = existing {
            // Persist before the swap: recovery must not depend on another
            // successful write/rename after rollback has already failed.
            recovery_record = Some(create_export_recovery_record(target, &tmp)?);
            let expected_digest = expected_hash.as_deref().ok_or("Missing selected export digest")?;
            let replaced = match replace {
                Some(custom) => {
                    crate::history::edit::verify_staged_export(&tmp, staged)?;
                    custom(&tmp, target, expected_meta, expected_digest, staged)
                }
                None => {
                    #[cfg(target_os = "macos")]
                    {
                        crate::history::edit::replace_existing_if_unchanged_macos(
                            &tmp,
                            target,
                            expected_meta,
                            expected_digest,
                            staged,
                            Some(expected_acl.as_ref().and_then(Option::as_deref)),
                        )
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        crate::history::edit::replace_existing_if_unchanged(
                            &tmp,
                            target,
                            expected_meta,
                            expected_digest,
                            staged,
                        )
                    }
                }
            };
            replaced.map_err(|e| {
                preserved_path = e.preserved_path.clone();
                format!("Replace export: {e}")
            })
        } else {
            crate::history::edit::verify_staged_export(&tmp, staged)?;
            std::fs::hard_link(&tmp, target).map_err(|e| format!("Create export without overwrite: {e}"))?;
            if let Err(error) = crate::history::edit::verify_published_export(target, staged) {
                preserved_path = Some(tmp.clone());
                return Err(format!("Published export verification failed: {error}"));
            }
            Ok(())
        }
    });
    // A successful replacement consumes the stage. A failed check, rollback
    // or new hard link leaves a name that we may remove only if we still own it.
    if preserved_path.is_none() && (result.is_err() || existing.is_none()) {
        let cleanup = crate::history::edit::verify_staged_export(&tmp, &staged)
            .and_then(|()| std::fs::remove_file(&tmp).map_err(|e| format!("remove staged export: {e}")));
        if let Err(error) = cleanup {
            preserved_path = Some(tmp.clone());
            result = Err(format!("{}; {error} (target {})",
                result.err().unwrap_or_else(|| "Export written".into()), target.display()));
        }
    }
    if let Some(path) = preserved_path {
        let error = format!("{}; recoverable file preserved at {}",
            result.err().unwrap_or_else(|| "Export written".into()), path.display());
        let record = match recovery_record {
            Some(record) => record,
            None => create_export_recovery_record(target, &tmp)
                .map_err(|record_error| format!("{error}; {record_error}"))?,
        };
        return Err(format!("{error}; recovery record retained at {}", record.display()));
    }
    if let Some(record) = recovery_record {
        if let Err(e) = std::fs::remove_file(&record) {
            return Err(format!("{}; remove export recovery record {}: {e}",
                result.err().unwrap_or_else(|| "Export written".into()), record.display()));
        }
    }
    result
}

/// Like native edit backups, recovery metadata is discoverable beside the
/// selected file. create_new refuses to overwrite an earlier unresolved export
/// (including a symlink); no transcript bytes are copied into the record.
fn create_export_recovery_record(target: &std::path::Path, staged: &std::path::Path) -> Result<std::path::PathBuf, String> {
    use std::io::Write;
    #[derive(Serialize)]
    struct RecoveryRecord<'a> {
        version: u8,
        target: &'a std::path::Path,
        staged: &'a std::path::Path,
        original: std::path::PathBuf,
    }
    use sha2::{Digest, Sha256};
    let target_name = target.file_name().ok_or("Missing export filename")?;
    let digest = Sha256::digest(target_name.to_string_lossy().as_bytes());
    let suffix = digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let record = target.with_file_name(format!(".ccgui-export-recovery-{suffix}.json"));
    let bytes = serde_json::to_vec_pretty(&RecoveryRecord {
        version: 1, target, staged,
        original: crate::history::edit::export_displaced_path(staged),
    }).map_err(|e| format!("encode export recovery record: {e}"))?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.access_mode(0x4000_0000 | 0x0002_0000 | 0x0004_0000).share_mode(0);
    }
    let mut file = options.open(&record)
        .map_err(|e| format!("create export recovery record {}; resolve any previous recovery before retrying: {e}", record.display()))?;
    let result = (|| {
        crate::history::edit::secure_private_file(&file)?;
        file.write_all(&bytes).and_then(|()| file.sync_all())
            .map_err(|e| format!("write export recovery record {}: {e}", record.display()))?;
        #[cfg(unix)]
        std::fs::File::open(target.parent().ok_or("Missing export directory")?)
            .and_then(|directory| directory.sync_all())
            .map_err(|e| format!("flush export recovery directory: {e}"))?;
        Ok(())
    })();
    drop(file);
    if let Err(error) = result {
        return match std::fs::remove_file(&record) {
            Ok(()) => Err(error),
            Err(cleanup) => Err(format!("{error}; remove incomplete recovery record {}: {cleanup}", record.display())),
        };
    }
    Ok(record)
}

fn export_file_hash(path: &std::path::Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("Read export target: {e}"))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|e| format!("Read export target: {e}"))?;
        if count == 0 { break; }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// The file a write to `path` should land in: the symlink's target when
/// `path` is a link (even a dangling one), else `path` itself.
fn write_target(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let is_link = std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);
    if !is_link {
        return Ok(path.to_path_buf());
    }
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return Ok(resolved);
    }
    let link = std::fs::read_link(path).map_err(|e| format!("read link {}: {e}", path.display()))?;
    Ok(match path.parent() {
        Some(parent) if link.is_relative() => parent.join(link),
        _ => link,
    })
}

fn write_staged(tmp: &std::path::Path, content: &str, #[cfg(unix)] mode: u32, existing: Option<&std::fs::Metadata>) -> Result<(), String> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(tmp)
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    file.write_all(content.as_bytes())
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    #[cfg(not(unix))]
    let _ = existing;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Some(existing) = existing {
            // Ownership must precede mode: chown can clear set-id bits.
            rustix::fs::fchown(&file,
                Some(rustix::fs::Uid::from_raw(existing.uid())),
                Some(rustix::fs::Gid::from_raw(existing.gid())),
            ).map_err(|e| format!("preserve export ownership {}: {e}", tmp.display()))?;
        }
        // Set the final mode after writing. open() applies the umask and
        // writing can clear special mode bits on an existing export.
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("chmod {}: {e}", tmp.display()))?;
    }
    file.sync_all().map_err(|e| format!("flush {}: {e}", tmp.display()))
}

/// One-time import of the legacy app's sidebar groups. Group definitions
/// merge into our settings.json (matched by name; unseen legacy groups keep
/// their id and relative order, appended after existing entries), and each
/// already-imported workspace row picks up its legacy `settings.groupId`.
/// Assignments the user already made in the new app win (the `group_id IS
/// NULL` guard); any `workspaceGroupAssignments` written by interim builds is
/// absorbed into the workspaces table and the obsolete key stripped. Guarded
/// by a db meta flag; a fresh machine just records the flag.
pub fn import_legacy_groups_once(db: &crate::db::Db) -> Result<(), String> {
    {
        let conn = db.0.lock();
        let done = conn
            .query_row(
                "SELECT value FROM meta WHERE key='legacy_groups_import_v1'",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok();
        if done.is_some() {
            return Ok(());
        }
    }
    {
        // Raw read-modify-write of settings.json: same write lock as every
        // other writer, so a concurrent persist cannot be overwritten.
        let _guard = settings_write_lock();
        import_legacy_groups_from(
            db,
            &crate::paths::settings_path(),
            &crate::paths::legacy_settings_path(),
            &crate::paths::legacy_workspaces_path(),
        )?;
    }
    let conn = db.0.lock();
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('legacy_groups_import_v1', '1')",
        [],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn import_legacy_groups_from(
    db: &crate::db::Db,
    settings_path: &std::path::Path,
    legacy_settings_path: &std::path::Path,
    legacy_workspaces_path: &std::path::Path,
) -> Result<(), String> {
    let conn = db.0.lock();
    // Raw JSON on our side: unrelated keys survive untouched and the obsolete
    // assignments key can be stripped precisely.
    let mut root: Value = match std::fs::read_to_string(settings_path) {
        Ok(content) if !content.trim().is_empty() => serde_json::from_str(&content)
            .map_err(|e| format!("parse {}: {e}", settings_path.display()))?,
        _ => Value::Object(serde_json::Map::new()),
    };
    if !root.is_object() {
        return Err(format!("{}: not a JSON object", settings_path.display()));
    }

    let legacy_groups: Vec<Value> = std::fs::read_to_string(legacy_settings_path)
        .ok()
        .and_then(|c| serde_json::from_str::<Value>(&c).ok())
        .and_then(|v| v.get("workspaceGroups").and_then(Value::as_array).cloned())
        .unwrap_or_default();

    let mut groups: Vec<Value> = root
        .get("workspaceGroups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut next_sort = groups
        .iter()
        .filter_map(|g| g.get("sortOrder").and_then(Value::as_i64))
        .max()
        .map(|m| m + 1)
        .unwrap_or(0);
    // Legacy group id -> our group id; a name collision adopts the existing
    // group's id so legacy assignments still resolve.
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut changed = false;
    for legacy in &legacy_groups {
        let Some(name) = legacy
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.trim().is_empty())
        else {
            continue;
        };
        let legacy_id = legacy.get("id").and_then(Value::as_str).unwrap_or("");
        if let Some(existing) = groups
            .iter()
            .find(|g| g.get("name").and_then(Value::as_str) == Some(name))
        {
            if !legacy_id.is_empty() {
                if let Some(new_id) = existing.get("id").and_then(Value::as_str) {
                    id_map.insert(legacy_id.to_string(), new_id.to_string());
                }
            }
            continue;
        }
        let new_id = if legacy_id.is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            legacy_id.to_string()
        };
        if !legacy_id.is_empty() {
            id_map.insert(legacy_id.to_string(), new_id.clone());
        }
        groups.push(serde_json::json!({
            "id": new_id,
            "name": name,
            "sortOrder": next_sort,
            "copiesFolder": legacy.get("copiesFolder").cloned().unwrap_or(Value::Null),
        }));
        next_sort += 1;
        changed = true;
    }

    let valid_ids: std::collections::HashSet<String> = groups
        .iter()
        .filter_map(|g| g.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    // Interim builds stored assignments in settings.json; move them onto the
    // workspace rows (they reference workspace ids directly) and drop the key.
    let stale: Vec<(String, String)> = root
        .get("workspaceGroupAssignments")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(ws_id, gid)| {
                    gid.as_str()
                        .filter(|g| valid_ids.contains(*g))
                        .map(|g| (ws_id.clone(), g.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    if root
        .as_object_mut()
        .and_then(|m| m.remove("workspaceGroupAssignments"))
        .is_some()
    {
        changed = true;
    }

    // Legacy workspaces.json is a bare array; path is the join key because a
    // path conflict during the workspace import keeps the new-app row id.
    let legacy_assignments: Vec<(String, String)> = std::fs::read_to_string(legacy_workspaces_path)
        .ok()
        .and_then(|c| serde_json::from_str::<Value>(&c).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|w| {
            let path = w.get("path").and_then(Value::as_str)?.trim();
            let gid = w.pointer("/settings/groupId").and_then(Value::as_str)?;
            let new_gid = id_map
                .get(gid)
                .cloned()
                .or_else(|| valid_ids.contains(gid).then(|| gid.to_string()))?;
            (!path.is_empty()).then(|| (path.to_string(), new_gid))
        })
        .collect();

    if !groups.is_empty() || root.get("workspaceGroups").is_some() {
        root["workspaceGroups"] = Value::Array(groups);
    }
    if changed {
        let content = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
        atomic_write(settings_path, &content)?;
    }

    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    // New-app explicit assignments first; legacy only fills what is still
    // ungrouped.
    for (ws_id, gid) in &stale {
        tx.execute(
            "UPDATE workspaces SET group_id=?2 WHERE id=?1 AND group_id IS NULL",
            rusqlite::params![ws_id, gid],
        )
        .map_err(|e| e.to_string())?;
    }
    for (path, gid) in &legacy_assignments {
        tx.execute(
            "UPDATE workspaces SET group_id=?2 WHERE path=?1 AND group_id IS NULL",
            rusqlite::params![path, gid],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

use tauri::Emitter;

#[tauri::command]
pub fn get_app_settings() -> Result<AppSettings, String> {
    read_settings()
}

/// Fields owned by a dedicated command keep their stored value when a
/// full-object write leaves them unset: `update_app_settings` replaces the
/// whole file, and a surface that never loaded the field must not silently
/// reset the user's choice (an "off" analytics switch turning back on).
pub(crate) fn keep_unset_dedicated_fields(incoming: &mut AppSettings, current: &AppSettings) {
    if incoming.analytics_enabled.is_none() {
        incoming.analytics_enabled = current.analytics_enabled;
    }
}

#[tauri::command]
pub fn update_app_settings<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    settings: AppSettings,
) -> Result<(), String> {
    update_app_settings_merged(app, settings, None)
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
            settings.workspace_default_engines.insert(workspace_id, engine);
        }
        let content = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
        atomic_write(&crate::paths::settings_path(), &content)?;
        settings.workspace_default_engines
    };
    let _ = app.emit("settings://changed", ());
    Ok(engines)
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
        let current = read_settings();
        if let Some(merge) = remote_merge {
            let current = current.as_ref().map_err(|e| format!("read settings: {e}"))?;
            settings = merge(settings, current);
        }
        let current = current.ok();
        // A typo in the executable picker must not commit a warning that
        // silently clears the previous override. Unchanged, stale paths can
        // still be discarded by the usual settings migration below.
        if let Some(bin) = settings.bin_override("codex").filter(|s| !s.trim().is_empty()) {
            if Some(bin) != current.as_ref().and_then(|s| s.bin_override("codex")) {
                validate_bin_override(bin)?;
            }
        }
        let prev_home = current.as_ref().and_then(|s| s.codex_home.clone());
        if let Some(current) = current.as_ref() {
            keep_unset_dedicated_fields(&mut settings, current);
            settings.workspace_default_engines = current.workspace_default_engines.clone();
        }
        let result = match persist_settings_committed(&mut settings) {
            Ok(Some(warning)) => Err(warning),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        (prev_home, result)
    };
    // Other surfaces (the composer's proxy toggle) follow along without
    // re-reading settings.json.
    let _ = app.emit("settings://changed", ());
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
    // Reject only the offending bin-override fields: the rest of the settings
    // still persist, and the warning names what was dropped.
    let mut rejected = Vec::new();
    settings.bin_overrides.retain(|key, value| {
        let Some(text) = value.as_str() else {
            return true; // non-string extras round-trip untouched
        };
        if !key.ends_with("Bin") || text.trim().is_empty() {
            return true;
        }
        match validate_bin_override(text) {
            Ok(_) => true,
            Err(reason) => {
                rejected.push(format!("{key}: {reason}"));
                false
            }
        }
    });
    // Same spawn-target validation as bin overrides; an invalid shell path is
    // dropped so a typo can never wedge every terminal spawn.
    if let Some(shell) = settings.terminal_shell_path.take() {
        let trimmed = shell.trim().to_string();
        if !trimmed.is_empty() {
            match validate_bin_override(&trimmed) {
                Ok(_) => settings.terminal_shell_path = Some(trimmed),
                Err(reason) => rejected.push(format!("terminalShellPath: {reason}")),
            }
        }
    }
    if let Some(home) = settings.codex_home.take() {
        let trimmed = home.trim().to_string();
        if !trimmed.is_empty() {
            match validate_home_override(&trimmed) {
                Ok(path) => settings.codex_home = Some(path.to_string_lossy().into_owned()),
                Err(reason) => rejected.push(format!("codexHome: {reason}")),
            }
        }
    }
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

/// A submitted pairing key is accepted only when one is configured and the two
/// match, case-insensitively (the caller normalises the form field). The cases
/// that must never pass — no key configured, an empty submission, the
/// `--------` the UI shows while authorization is off — are pinned by a test.
pub(crate) fn pairing_key_matches(expected: &str, submitted: &str) -> bool {
    !expected.is_empty() && !submitted.is_empty() && submitted.eq_ignore_ascii_case(expected)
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

/// Spend the pairing key on one device: rotates `settings` in place and
/// answers whether the browser may be admitted. Pure, so the property that
/// matters — a code opens exactly one pairing — is pinned by a test without a
/// running app; `consume_web_auth_key` adds the lock and the disk round-trip.
fn spend_pair_key(settings: &mut AppSettings, submitted: &str) -> bool {
    if !settings.web_auth_enabled {
        return false;
    }
    if !pairing_key_matches(
        settings.web_auth_key.as_deref().unwrap_or_default(),
        submitted,
    ) {
        return false;
    }
    settings.web_auth_key = Some(generate_pair_key());
    true
}

/// Spend the pairing key on one device: compare and rotate under a single
/// lock, so a code is good for exactly one pairing. `false` means the browser
/// must not be admitted — wrong key, or the switch is off and there is nothing
/// to pair with.
pub fn consume_web_auth_key(app: &tauri::AppHandle, submitted: &str) -> Result<bool, String> {
    let _guard = settings_write_lock();
    let mut settings = read_settings()?;
    if !spend_pair_key(&mut settings, submitted) {
        return Ok(false);
    }
    let warning = persist_settings_committed(&mut settings)?;
    announce_settings(app);
    if let Some(warning) = warning {
        eprintln!("[settings] pairing key committed with warning: {warning}");
    }
    Ok(true)
}

/// Rotate the pairing key (only when the switch is on) and tell every surface
/// that settings moved. Used on a timer and by the 换一个 button, so a code
/// never lingers even when nobody pairs with it.
pub fn rotate_web_auth_key(app: &tauri::AppHandle) -> Result<(), String> {
    let _guard = settings_write_lock();
    let mut settings = read_settings()?;
    if !settings.web_auth_enabled {
        return Ok(());
    }
    settings.web_auth_key = Some(generate_pair_key());
    let warning = persist_settings_committed(&mut settings)?;
    announce_settings(app);
    if let Some(warning) = warning {
        eprintln!("[settings] pairing key rotation committed with warning: {warning}");
    }
    Ok(())
}

/// Through the sink: the webview *and* every browser attached over the bridge
/// must see the new code, or a phone would keep showing one that is spent.
pub(crate) fn announce_settings(app: &tauri::AppHandle) {
    use crate::event_sink::Emit;
    use tauri::Manager;
    app.state::<crate::AppState>()
        .emitters
        .emit_json("settings://changed", "null");
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest as _;

    fn write_scratch() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ccgui-atomic-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn staged_path(dir: &std::path::Path) -> std::path::PathBuf {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().to_string_lossy().starts_with(".ccgui-write-") && path.extension().is_some_and(|extension| extension == "tmp"))
            .expect("export staging file")
    }

    #[test]
    fn failed_staged_write_removes_the_stage_still_owned_by_its_handle() {
        let dir = write_scratch();
        let tmp = dir.join(".ccgui-write-owned.tmp");
        use std::io::Write;
        let mut file = create_export_stage(&tmp).unwrap();
        file.write_all(b"partial").unwrap();
        #[cfg(windows)]
        assert!(std::fs::File::open(&tmp).is_err(), "partial content must remain exclusive");
        let detail = staged_write_failure(&tmp, file, "pin staged export failed".into());
        assert_eq!(detail, "pin staged export failed");
        assert!(!tmp.exists());
        std::fs::File::create_new(&tmp).expect("staging name must be immediately reusable");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn export_never_overwrites_an_occupied_windows_backup_name() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let mut backup = None;
        let result = atomic_export_checked(&target, "export", Some(&selected), || {
            let path = crate::history::edit::export_displaced_path(&staged_path(&dir));
            std::fs::write(&path, "concurrent writer").unwrap();
            backup = Some(path);
            Ok(())
        });
        assert!(result.is_err(), "occupied backup was overwritten");
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(backup.unwrap()).unwrap(), b"concurrent writer");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn export_rollback_keeps_the_original_when_the_stage_name_is_reused() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked(&target, "export", Some(&selected), || {
            let temp = staged_path(&dir);
            let published = target.clone();
            crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    std::fs::write(temp, "another writer").unwrap();
                    std::fs::write(published, "changed").unwrap();
                }));
            });
            Ok(())
        }).unwrap_err();
        assert!(error.contains("rollback failed"), "{error}");
        assert!(error.contains("recovery record retained"), "{error}");
        let temp = staged_path(&dir);
        assert_eq!(std::fs::read(&temp).unwrap(), b"another writer");
        assert_eq!(std::fs::read(crate::history::edit::export_displaced_path(&temp)).unwrap(), b"original");
        assert_eq!(std::fs::read(&target).unwrap(), b"changed");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_recovery_record_is_private_discoverable_and_refuses_overwrite() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        let staged = dir.join(".ccgui-write-random.tmp");
        let record = create_export_recovery_record(&target, &staged).unwrap();
        assert_eq!(record, dir.join(format!(".ccgui-export-recovery-{}.json", sha2::Sha256::digest(b"report.md").iter().map(|byte| format!("{byte:02x}")).collect::<String>())));
        let metadata: serde_json::Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        assert_eq!(metadata["target"], target.to_string_lossy().as_ref());
        assert_eq!(metadata["staged"], staged.to_string_lossy().as_ref());
        assert!(create_export_recovery_record(&target, &staged).is_err());
        #[cfg(unix)]
        assert_eq!(mode_of(&record), 0o600);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_overwrite_supports_near_limit_target_names() {
        let dir = write_scratch();
        let name = format!("{}.md", "a".repeat(251));
        assert_eq!(name.len(), 254);
        let target = dir.join(&name);
        let staged = dir.join(format!(".ccgui-write-{}.tmp", uuid::Uuid::new_v4().simple()));
        let record = create_export_recovery_record(&target, &staged).unwrap();
        for path in [&staged, &record, &crate::history::edit::export_displaced_path(&staged)] {
            assert!(path.file_name().unwrap().to_string_lossy().len() <= 100, "{}", path.display());
        }
        std::fs::remove_file(&record).unwrap();

        // Keep the live path comfortably below Win32 MAX_PATH. The long
        // component above is validated without creating it on disk.
        let live_name = "near-limit.md";
        let target = dir.join(live_name);
        std::fs::write(&target, "old").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        atomic_export_checked(&target, "new", Some(&selected), || Ok(())).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_truncation_during_check_preserves_stage_and_recovery_record() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked(&target, "new export", Some(&selected), || {
            let temp = staged_path(&dir);
            std::fs::OpenOptions::new().write(true).truncate(true).open(temp).unwrap();
            Ok(())
        }).unwrap_err();
        assert!(error.contains("The staged export changed before publication"), "{error}");
        assert!(error.contains("recoverable file preserved at"), "{error}");
        assert!(error.contains("recovery record retained at"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_same_length_mutation_during_check_preserves_stage_and_original() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked(&target, "new export", Some(&selected), || {
            let temp = staged_path(&dir);
            std::fs::write(temp, "other text").unwrap();
            Ok(())
        }).unwrap_err();
        assert!(error.contains("The staged export changed before publication"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"other text");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_identical_content_replacement_during_check_fails_identity_check() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked(&target, "new export", Some(&selected), || {
            let temp = staged_path(&dir);
            let replacement = dir.join("identical-stage");
            std::fs::write(&replacement, "new export").unwrap();
            std::fs::rename(replacement, temp).unwrap();
            Ok(())
        }).unwrap_err();
        assert!(error.contains("The staged export changed before publication"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"new export");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn new_export_checks_the_published_identity_and_preserves_competing_files() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        let other = dir.join("other");
        std::fs::write(&other, "same bytes").unwrap();
        let published = target.clone();
        crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || std::fs::rename(other, published).unwrap()));
        });
        let error = atomic_export_checked(&target, "same bytes", None, || Ok(())).unwrap_err();
        assert!(error.contains("Published export verification failed"), "{error}");
        assert!(error.contains("recovery record retained at"), "{error}");
        let stage = staged_path(&dir);
        std::fs::write(&target, "changed").unwrap();
        assert_eq!(std::fs::read(stage).unwrap(), b"same bytes");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_failed_check_never_removes_an_identical_replacement_stage() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        let error = atomic_export_checked(&target, "same", None, || {
            let replacement = dir.join("replacement");
            std::fs::write(&replacement, "same").unwrap();
            std::fs::rename(replacement, staged_path(&dir)).unwrap();
            Err("selection changed".into())
        }).unwrap_err();
        assert!(error.contains("selection changed"), "{error}");
        assert!(error.contains("recovery record retained at"), "{error}");
        assert!(!target.exists());
        assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"same");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_rechecks_displaced_bytes_after_publication() {
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked(&target, "new export", Some(&selected), || {
            let displaced = crate::history::edit::export_displaced_path(&staged_path(&scratch.0));
            crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    std::fs::write(displaced, "external writer").unwrap();
                }));
            });
            Ok(())
        }).unwrap_err();
        assert!(error.contains("changed after selection"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"external writer");
    }

    #[test]
    fn export_post_exchange_corruption_preserves_original_corrupt_stage_and_record() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let target_for_hook = target.clone();
        crate::history::edit::EXPORT_AFTER_EXCHANGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                std::fs::write(target_for_hook, "corrupt!").unwrap();
            }));
        });
        let error = atomic_export_checked(&target, "new export", Some(&selected), || Ok(())).unwrap_err();
        assert!(error.contains("Published export verification failed"), "{error}");
        assert!(error.contains("recoverable file preserved at"), "{error}");
        assert!(error.contains("recovery record retained at"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(staged_path(&dir)).unwrap(), b"corrupt!");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_rollback_failure_keeps_preflushed_record_and_exact_original() {
        // Exercise the macOS/Linux post-exchange branch on every test host,
        // including metadata validation errors as well as a mismatching file.
        for (validation_error, original_at_stage) in [(false, false), (false, true), (true, false), (true, true)] {
            let dir = write_scratch();
            let target = dir.join("报告.md");
            let record = dir.join(format!(".ccgui-export-recovery-{}.json", sha2::Sha256::digest("报告.md".as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect::<String>()));
            let original = b"previous export\0\xff";
            std::fs::write(&target, original).unwrap();
            let selected = std::fs::metadata(&target).unwrap();
            let mut recorded_before_swap = Vec::new();
            let error = atomic_export_checked_with_replace(&target, "new export", Some(&selected), || Ok(()),
                |temp, target, _, _, _| {
                    recorded_before_swap = std::fs::read(&record).unwrap();
                    let metadata: serde_json::Value = serde_json::from_slice(&recorded_before_swap).unwrap();
                    let native_displaced = crate::history::edit::export_displaced_path(temp);
                    assert_eq!(metadata["original"], native_displaced.to_string_lossy().as_ref());
                    // Force macOS's original-at-stage state even on Windows,
                    // so the shared cleanup must retain that exact temp file.
                    let displaced = if original_at_stage { temp.to_path_buf() } else { native_displaced };
                    assert_eq!(std::fs::read(target).unwrap(), original, "record precedes displacement");
                    let holding = dir.join("simulated-swap");
                    std::fs::rename(target, &holding).unwrap();
                    std::fs::rename(temp, target).unwrap();
                    std::fs::rename(&holding, &displaced).unwrap();
                    let matched = if validation_error {
                        Err(std::io::Error::other("simulated validation error"))
                    } else { Ok(false) };
                    crate::history::edit::finish_swapped_replacement(&displaced, target, matched, None, || {
                        std::fs::write(target, "external winner").unwrap();
                        Err(std::io::Error::other("simulated rollback failure"))
                    })
                }).unwrap_err();
            assert!(error.contains("rollback failed"));
            assert!(error.contains(&record.display().to_string()));
            assert_eq!(std::fs::read(&record).unwrap(), recorded_before_swap);
            // Recover using only the selected filename after discarding the
            // one-shot error/token: the random staging name is in the record.
            let metadata: serde_json::Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
            let field = if original_at_stage { "staged" } else { "original" };
            let displaced = std::path::Path::new(metadata[field].as_str().unwrap());
            assert!(error.contains(&displaced.display().to_string()));
            assert_eq!(std::fs::read(displaced).unwrap(), original);
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "external winner");
            let current = std::fs::metadata(&target).unwrap();
            assert!(atomic_export_checked(&target, "retry", Some(&current), || Ok(())).is_err());
            assert_eq!(std::fs::read(displaced).unwrap(), original);
            assert_eq!(std::fs::read(&record).unwrap(), recorded_before_swap);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, "no extra staged exports survive");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn export_conflict_with_successful_rollback_removes_record_and_stage() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "original").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let error = atomic_export_checked_with_replace(&target, "new", Some(&selected), || Ok(()),
            |temp, target, _, _, staged| {
                let holding = dir.join("simulated-swap");
                std::fs::rename(target, &holding).unwrap();
                std::fs::rename(temp, target).unwrap();
                std::fs::rename(&holding, temp).unwrap();
                crate::history::edit::finish_swapped_replacement(temp, target, Ok(false), Some(&staged.sha256), || {
                    std::fs::rename(target, &holding)?;
                    std::fs::rename(temp, target)?;
                    std::fs::rename(&holding, temp)
                })
            }).unwrap_err();
        assert!(error.contains("changed after selection"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_rollback_race_preserves_external_versions_a_and_b() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        let original = b"original export!";
        let version_a = b"version A export";
        let version_b = b"version B export";
        assert_eq!(original.len(), version_a.len());
        std::fs::write(&target, original).unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        let original_modified = selected.modified().unwrap();
        let record = dir.join(format!(
            ".ccgui-export-recovery-{}.json",
            sha2::Sha256::digest(b"report.md").iter().map(|byte| format!("{byte:02x}")).collect::<String>()
        ));
        let mut staged_path = None;
        let mut recorded_before_swap = Vec::new();
        let error = atomic_export_checked_with_replace(
            &target, "staged export", Some(&selected), || Ok(()),
            |temp, target, _selected, expected_hash, staged| {
                staged_path = Some(temp.to_path_buf());
                recorded_before_swap = std::fs::read(&record).unwrap();
                assert_eq!(staged.sha256, export_file_hash(temp).unwrap());
                assert_eq!(std::fs::read(temp).unwrap().as_slice(), &b"staged export"[..]);

                // After the final check, an external writer replaces the target
                // with A, keeping the same size and mtime as the original.
                std::fs::write(target, version_a).unwrap();
                std::fs::OpenOptions::new().write(true).open(target).unwrap()
                    .set_modified(original_modified).unwrap();
                assert_eq!(std::fs::metadata(target).unwrap().len(), selected.len());
                assert_eq!(std::fs::metadata(target).unwrap().modified().unwrap(), original_modified);

                // First swap exchanges the staged export with A.
                let holding = dir.join("swap1-holding");
                std::fs::rename(target, &holding).unwrap();
                std::fs::rename(temp, target).unwrap();
                std::fs::rename(&holding, temp).unwrap();
                assert_eq!(std::fs::read(target).unwrap().as_slice(), &b"staged export"[..]);
                assert_eq!(std::fs::read(temp).unwrap().as_slice(), &version_a[..]);

                // While A is being verified, another thread renames B onto target.
                let b_source = dir.join("version-b-source");
                std::fs::write(&b_source, version_b).unwrap();
                let (verification_started, wait_for_verification) = std::sync::mpsc::channel();
                let (b_installed, wait_for_b) = std::sync::mpsc::channel();
                let target_for_writer = target.to_path_buf();
                let writer = std::thread::spawn(move || {
                    wait_for_verification.recv().unwrap();
                    std::fs::rename(&b_source, &target_for_writer).unwrap();
                    b_installed.send(()).unwrap();
                });
                let a_bytes = std::fs::read(temp).unwrap();
                verification_started.send(()).unwrap();
                wait_for_b.recv().unwrap();
                writer.join().unwrap();
                assert_eq!(a_bytes.as_slice(), &version_a[..]);
                assert_eq!(std::fs::read(target).unwrap().as_slice(), &version_b[..]);
                let matched = Ok(export_file_hash(temp).unwrap() == expected_hash);

                // Rollback swaps B into temp; the staged export was displaced.
                crate::history::edit::finish_swapped_replacement(
                    temp, target, matched, Some(&staged.sha256), || {
                        let rollback_holding = dir.join("rollback-holding");
                        std::fs::rename(target, &rollback_holding)?;
                        std::fs::rename(temp, target)?;
                        std::fs::rename(&rollback_holding, temp)
                    },
                )
            },
        ).unwrap_err();

        let staged_path = staged_path.expect("replace was called");
        assert_eq!(std::fs::read(&target).unwrap().as_slice(), &version_a[..], "A stays recoverable at target");
        assert_eq!(std::fs::read(&staged_path).unwrap().as_slice(), &version_b[..], "B stays recoverable at staged path");
        assert_eq!(std::fs::read(&record).unwrap(), recorded_before_swap, "recovery record retained");
        assert!(error.contains(&target.display().to_string()), "{error}");
        assert!(error.contains(&staged_path.display().to_string()), "{error}");
        assert!(error.contains(&record.display().to_string()), "{error}");
        let leftovers = std::fs::read_dir(&dir).unwrap()
            .map(|entry| entry.unwrap().path()).collect::<Vec<_>>();
        assert_eq!(leftovers.len(), 3, "only target, staged path, and record remain: {leftovers:?}");
        assert!(leftovers.contains(&target));
        assert!(leftovers.contains(&staged_path));
        assert!(leftovers.contains(&record));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn successful_export_replacement_removes_staging_files() {
        let dir = write_scratch();
        let target = dir.join("report.md");
        std::fs::write(&target, "old").unwrap();
        let selected = std::fs::metadata(&target).unwrap();
        atomic_export_checked(&target, "new", Some(&selected), || Ok(())).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        let leftovers = std::fs::read_dir(&dir).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(leftovers.len(), 1);
        assert_eq!(leftovers[0].file_name(), "report.md");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn export_staging_never_chmods_copied_security_metadata() {
        // Run on every host: Windows CI must also guard the macOS contract.
        // Behavioral ACL coverage below only runs on macOS.
        let source = include_str!("settings.rs");
        let staging = source.split_once("fn write_export_staged(").unwrap().1
            .split_once("pub(crate) fn atomic_export_checked(").unwrap().0;
        assert!(staging.contains("crate::history::edit::preserve_source_permissions(source, &file)?;"));
        assert!(!staging.contains("set_permissions("),
            "export staging must leave mode and ACL preservation to the shared helper");
    }

    #[cfg(unix)]
    #[test]
    fn export_overwrite_preserves_unix_ownership_and_special_mode_bits() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = write_scratch();
        let target = dir.join("report.md");
        for mode in [0o600, 0o640, 0o750, 0o6750] {
            std::fs::write(&target, "old").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode)).unwrap();
            let before = std::fs::metadata(&target).unwrap();
            assert_eq!(before.mode() & 0o7777, mode, "fixture mode");
            atomic_export_checked(&target, "new export", Some(&before), || Ok(())).unwrap();
            let after = std::fs::metadata(&target).unwrap();
            assert_eq!(after.mode() & 0o7777, mode);
            assert_eq!((after.uid(), after.gid()), (before.uid(), before.gid()));
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "new export");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    fn mode_of(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn workspace_default_engines_round_trip_and_default_empty() {
        let mut value = serde_json::to_value(AppSettings::default()).unwrap();
        let object = value.as_object_mut().unwrap();
        assert!(object.remove("workspaceDefaultEngines").is_some());
        let mut settings: AppSettings = serde_json::from_value(value).unwrap();
        assert!(settings.workspace_default_engines.is_empty());
        settings.workspace_default_engines.insert("a".into(), "codex".into());
        settings.workspace_default_engines.insert("b".into(), "claude".into());
        let decoded: AppSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(decoded.workspace_default_engines, settings.workspace_default_engines);
    }

    #[test]
    fn workspace_extensions_ignore_legacy_keys_and_late_full_settings_writes() {
        use crate::workspace_extensions::{omp_enabled, save_omp, save_pi, trusted_pi_root};
        let scratch = Scratch::new();
        let root = scratch.path("registered");
        std::fs::create_dir(&root).unwrap();
        let path = root.to_str().unwrap();
        let db_path = scratch.path("app.db");
        let db = crate::db::Db::open_at(&db_path).unwrap();
        insert_workspace(&db, "w", path);
        let settings_path = scratch.path("settings.json");
        let old = serde_json::json!({
            "piApprovedWorkspacePaths": [path], "piWorkspaceExtensions": true,
            "ompWorkspaceExtensions": true, "claudeBin": scratch.path("missing-bin"),
            "unrelatedExtra": true
        });
        std::fs::write(&settings_path, old.to_string()).unwrap();
        let mut late: AppSettings = serde_json::from_value(old).unwrap();
        assert!(!omp_enabled(&db).unwrap());
        assert!(trusted_pi_root(&db, path, None).unwrap().is_none());
        assert!(save_pi(&db, "w", path, true).unwrap());
        assert!(save_omp(&db, true).unwrap());
        assert!(trusted_pi_root(&db, path, None).unwrap().is_some());
        assert!(omp_enabled(&db).unwrap());
        assert!(!save_pi(&db, "w", path, false).unwrap());
        assert!(!save_omp(&db, false).unwrap());
        late.language = "en".into();
        let warning = persist_settings_to(&mut late, &settings_path).unwrap().unwrap();
        assert!(warning.contains("claudeBin"));
        let disk: Value = serde_json::from_slice(&std::fs::read(settings_path).unwrap()).unwrap();
        assert_eq!(disk["language"], "en");
        assert_eq!(disk["unrelatedExtra"], true);
        for key in ["piApprovedWorkspacePaths", "piWorkspaceExtensions", "ompWorkspaceExtensions"] {
            assert!(disk.get(key).is_none());
        }
        drop(db);
        let db = crate::db::Db::open_at(&db_path).unwrap();
        assert!(!omp_enabled(&db).unwrap());
        assert!(trusted_pi_root(&db, path, None).unwrap().is_none());
    }

    /// Rewriting another CLI's credential file (auth.json, ~/.claude.json)
    /// must never widen it, and a file an older build already widened to
    /// 0644 is narrowed back to owner-only on the next write.
    #[cfg(unix)]
    #[test]
    fn atomic_write_keeps_files_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = write_scratch();
        for (name, before) in [("auth.json", 0o600), ("widened.json", 0o644), ("group.json", 0o640)] {
            let path = dir.join(name);
            std::fs::write(&path, "{}").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(before)).unwrap();
            atomic_write(&path, r#"{"token":"x"}"#).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"token":"x"}"#);
            assert_eq!(mode_of(&path), 0o600, "{name}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_creates_new_files_owner_only() {
        let dir = write_scratch();
        let path = dir.join("config.json");
        atomic_write(&path, "{}").unwrap();
        assert_eq!(mode_of(&path), 0o600);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "macos")]
    mod macos_acl {
        pub(super) const ACL_TYPE_EXTENDED: libc::c_uint = 0x0000_0100;
        pub(super) const ACL_EXTENDED_ALLOW: libc::c_uint = 1;
        pub(super) const ACL_EXTENDED_DENY: libc::c_uint = 2;
        pub(super) const ACL_READ_DATA: libc::c_uint = 0x2;
        pub(super) const ACL_WRITE_DATA: libc::c_uint = 0x4;
        pub(super) const ACL_ENTRY_FILE_INHERIT: libc::c_uint = 0x20;
        pub(super) const ACL_ENTRY_DIRECTORY_INHERIT: libc::c_uint = 0x40;

        #[repr(align(4))]
        struct EveryoneUuid([u8; 16]);
        static EVERYONE_UUID: EveryoneUuid = EveryoneUuid([
            0xAB, 0xCD, 0xEF, 0xAB, 0xCD, 0xEF, 0xAB, 0xCD,
            0xEF, 0xAB, 0xCD, 0xEF, 0x00, 0x00, 0x00, 0x0C,
        ]);

        unsafe extern "C" {
            fn acl_init(count: libc::c_int) -> *mut libc::c_void;
            fn acl_create_entry(
                acl_p: *mut *mut libc::c_void,
                entry_p: *mut *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_set_tag_type(
                entry_d: *mut libc::c_void,
                tag_type: libc::c_uint,
            ) -> libc::c_int;
            fn acl_set_qualifier(
                entry_d: *mut libc::c_void,
                tag_qualifier_p: *const libc::c_void,
            ) -> libc::c_int;
            fn acl_get_permset(
                entry_d: *mut libc::c_void,
                permset_p: *mut *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_add_perm(
                permset_d: *mut libc::c_void,
                perm: libc::c_uint,
            ) -> libc::c_int;
            fn acl_get_flagset_np(
                obj_p: *mut libc::c_void,
                flagset_p: *mut *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_add_flag_np(
                flagset_d: *mut libc::c_void,
                flag: libc::c_uint,
            ) -> libc::c_int;
            fn acl_set_file(
                path_p: *const libc::c_char,
                ty: libc::c_uint,
                acl: *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_get_file(
                path_p: *const libc::c_char,
                ty: libc::c_uint,
            ) -> *mut libc::c_void;
            fn acl_get_fd(fd: libc::c_int) -> *mut libc::c_void;
            fn acl_get_entry(
                acl: *mut libc::c_void,
                entry_id: libc::c_int,
                entry: *mut *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_to_text(
                acl: *mut libc::c_void,
                len_p: *mut libc::ssize_t,
            ) -> *mut libc::c_char;
            fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
        }

        fn c_path(path: &std::path::Path) -> std::ffi::CString {
            std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap()
        }

        fn build(
            tag: libc::c_uint,
            perm: libc::c_uint,
            flags: &[libc::c_uint],
        ) -> *mut libc::c_void {
            let mut acl = unsafe { acl_init(1) };
            assert!(
                !acl.is_null(),
                "create ACL: {}",
                std::io::Error::last_os_error()
            );
            let mut entry: *mut libc::c_void = std::ptr::null_mut();
            assert_eq!(
                unsafe { acl_create_entry(&mut acl, &mut entry) },
                0,
                "add ACL entry: {}",
                std::io::Error::last_os_error()
            );
            assert!(!entry.is_null(), "add ACL entry did not populate entry");
            assert_eq!(
                unsafe { acl_set_tag_type(entry, tag) },
                0,
                "set ACL tag: {}",
                std::io::Error::last_os_error()
            );
            assert_eq!(
                unsafe { acl_set_qualifier(entry, EVERYONE_UUID.0.as_ptr().cast::<libc::c_void>()) },
                0,
                "set everyone ACL qualifier: {}",
                std::io::Error::last_os_error()
            );
            let mut permset: *mut libc::c_void = std::ptr::null_mut();
            assert_eq!(
                unsafe { acl_get_permset(entry, &mut permset) },
                0,
                "get ACL permset: {}",
                std::io::Error::last_os_error()
            );
            assert!(!permset.is_null(), "get ACL permset returned null");
            assert_eq!(
                unsafe { acl_add_perm(permset, perm) },
                0,
                "add ACL permission: {}",
                std::io::Error::last_os_error()
            );
            let mut flagset: *mut libc::c_void = std::ptr::null_mut();
            assert_eq!(
                unsafe { acl_get_flagset_np(entry, &mut flagset) },
                0,
                "get ACL flagset: {}",
                std::io::Error::last_os_error()
            );
            assert!(!flagset.is_null(), "get ACL flagset returned null");
            for flag in flags {
                assert_eq!(
                    unsafe { acl_add_flag_np(flagset, *flag) },
                    0,
                    "add ACL flag: {}",
                    std::io::Error::last_os_error()
                );
            }
            acl
        }

        pub(super) fn set_path(
            path: &std::path::Path,
            tag: libc::c_uint,
            perm: libc::c_uint,
            flags: &[libc::c_uint],
        ) {
            let path = c_path(path);
            let acl = build(tag, perm, flags);
            let result = unsafe { acl_set_file(path.as_ptr(), ACL_TYPE_EXTENDED, acl) };
            let err = std::io::Error::last_os_error();
            assert_eq!(
                unsafe { acl_free(acl) },
                0,
                "free ACL fixture: {}",
                std::io::Error::last_os_error()
            );
            assert_eq!(result, 0, "install ACL fixture: {err}");
        }

        fn acl_text(acl: *mut libc::c_void) -> String {
            let text = unsafe { acl_to_text(acl, std::ptr::null_mut()) };
            if text.is_null() {
                let err = std::io::Error::last_os_error();
                assert_eq!(
                    unsafe { acl_free(acl) },
                    0,
                    "free ACL handle: {}",
                    std::io::Error::last_os_error()
                );
                panic!("read ACL text: {err}");
            }
            let value = unsafe { std::ffi::CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned();
            assert_eq!(
                unsafe { acl_free(text.cast::<libc::c_void>()) },
                0,
                "free ACL text: {}",
                std::io::Error::last_os_error()
            );
            assert_eq!(
                unsafe { acl_free(acl) },
                0,
                "free ACL handle: {}",
                std::io::Error::last_os_error()
            );
            value
        }

        pub(super) fn text_for_fd(file: &std::fs::File) -> String {
            use std::os::fd::AsRawFd;
            let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
            assert!(
                !acl.is_null(),
                "fixture must have an extended ACL: {}",
                std::io::Error::last_os_error()
            );
            acl_text(acl)
        }

        pub(super) fn text_for_path(path: &std::path::Path) -> String {
            let path = c_path(path);
            let acl = unsafe { acl_get_file(path.as_ptr(), ACL_TYPE_EXTENDED) };
            assert!(
                !acl.is_null(),
                "fixture must have an extended ACL: {}",
                std::io::Error::last_os_error()
            );
            acl_text(acl)
        }

        pub(super) fn assert_no_fd_acl(file: &std::fs::File) {
            use std::os::fd::AsRawFd;
            let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
            if acl.is_null() {
                let err = std::io::Error::last_os_error();
                assert_eq!(
                    err.raw_os_error(),
                    Some(libc::ENOENT),
                    "unexpected error checking cleared ACL: {err}"
                );
                return;
            }
            let mut entry: *mut libc::c_void = std::ptr::null_mut();
            let result = unsafe { acl_get_entry(acl, 0, &mut entry) };
            let err = std::io::Error::last_os_error();
            assert_eq!(
                unsafe { acl_free(acl) },
                0,
                "free checked ACL: {}",
                std::io::Error::last_os_error()
            );
            assert!(
                result == -1 && err.raw_os_error() == Some(libc::EINVAL),
                "new export must have no extended ACL entries (result={result}, err={err})"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn export_overwrite_rejects_acl_added_before_check_returns_and_preserves_it() {
        let scratch = write_scratch();
        let target = scratch.join("export.json");
        std::fs::write(&target, "old").unwrap();
        let original = std::fs::metadata(&target).unwrap();
        let mut added_acl = String::new();
        let err = atomic_export_checked(&target, "new sensitive export", Some(&original), || {
            macos_acl::set_path(&target, macos_acl::ACL_EXTENDED_DENY, macos_acl::ACL_WRITE_DATA, &[]);
            let file = std::fs::File::open(&target).unwrap();
            added_acl = macos_acl::text_for_fd(&file);
            assert!(added_acl.contains(":everyone:") && added_acl.contains(":deny:") && added_acl.contains("write"));
            Ok(())
        })
        .expect_err("ACL added after selection/staging must abort as a conflict");
        assert!(err.contains("changed after selection"), "{err}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        let saved = std::fs::File::open(&target).unwrap();
        assert_eq!(macos_acl::text_for_fd(&saved), added_acl);
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn export_overwrite_preserves_everyone_deny_write_acl() {
        let scratch = write_scratch();
        let target = scratch.join("export.json");
        std::fs::write(&target, "old").unwrap();
        let source = std::fs::OpenOptions::new().read(true).write(true).open(&target).unwrap();
        macos_acl::set_path(&target, macos_acl::ACL_EXTENDED_DENY, macos_acl::ACL_WRITE_DATA, &[]);
        let before = macos_acl::text_for_fd(&source);
        assert!(before.contains(":everyone:") && before.contains(":deny:") && before.contains("write"), "fixture ACL: {before}");
        let original = source.metadata().unwrap();
        atomic_export_checked(&target, "new sensitive export", Some(&original), || Ok(())).unwrap();
        let saved = std::fs::File::open(&target).unwrap();
        assert_eq!(macos_acl::text_for_fd(&saved), before, "the entire ACL must survive unchanged");
        use std::os::unix::fs::MetadataExt;
        let updated = saved.metadata().unwrap();
        assert_eq!(updated.mode() & 0o7777, original.mode() & 0o7777);
        assert_eq!((updated.uid(), updated.gid()), (original.uid(), original.gid()));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new sensitive export");
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn new_export_clears_inherited_acl_before_publishing() {
        let scratch = write_scratch();
        let dir = scratch.join("inherited");
        std::fs::create_dir(&dir).unwrap();
        macos_acl::set_path(
            &dir,
            macos_acl::ACL_EXTENDED_ALLOW,
            macos_acl::ACL_READ_DATA,
            &[
                macos_acl::ACL_ENTRY_FILE_INHERIT,
                macos_acl::ACL_ENTRY_DIRECTORY_INHERIT,
            ],
        );
        let before = macos_acl::text_for_path(&dir);
        assert!(
            before.contains(":everyone:")
                && before.contains(":allow,")
                && before.contains("read")
                && before.contains("file_inherit")
                && before.contains("directory_inherit"),
            "fixture ACL: {before}"
        );
        let target = dir.join("new-export.json");
        atomic_export_checked(&target, "sensitive export", None, || Ok(())).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "sensitive export");
        let file = std::fs::File::open(&target).unwrap();
        macos_acl::assert_no_fd_acl(&file);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(scratch);
    }

    /// Dotfile managers (stow, chezmoi) keep configs as symlinks: write
    /// through to the target instead of replacing the link with a file.
    #[cfg(unix)]
    #[test]
    fn atomic_write_writes_through_a_symlink() {
        let dir = write_scratch();
        let real = dir.join("real.json");
        let link = dir.join("link.json");
        std::fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        atomic_write(&link, "new").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The staging file must not collide with a real sibling: the old fixed
    /// `<stem>.tmp` name clobbered e.g. `auth.tmp` and raced concurrent writers.
    #[test]
    fn atomic_write_leaves_siblings_and_no_staging_file() {
        let dir = write_scratch();
        let path = dir.join("auth.json");
        let sibling = dir.join("auth.tmp");
        std::fs::write(&sibling, "keep").unwrap();
        atomic_write(&path, "{}").unwrap();
        assert_eq!(std::fs::read_to_string(&sibling).unwrap(), "keep");
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["auth.json".to_string(), "auth.tmp".to_string()]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn full_update_without_the_analytics_choice_keeps_the_stored_one() {
        let mut stored = AppSettings::default();
        stored.analytics_enabled = Some(false);
        // A full-object write from a surface that never saw the field.
        let mut incoming = AppSettings::default();
        keep_unset_dedicated_fields(&mut incoming, &stored);
        assert_eq!(incoming.analytics_enabled, Some(false));

        // An explicit value is never overridden.
        let mut explicit = AppSettings::default();
        explicit.analytics_enabled = Some(true);
        keep_unset_dedicated_fields(&mut explicit, &stored);
        assert_eq!(explicit.analytics_enabled, Some(true));
    }

    #[test]
    fn bin_override_key_camel_cases_hyphenated_engine_ids() {
        assert_eq!(bin_override_key("claude"), "claudeBin");
        assert_eq!(bin_override_key("qoder"), "qoderBin");
        assert_eq!(bin_override_key("qoder-cn"), "qoderCnBin");
    }

    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir()
                .join(format!("ccgui-next-settings-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self, name: &str) -> std::path::PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn insert_workspace(db: &crate::db::Db, id: &str, path: &str) {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, ?3)",
            rusqlite::params![id, path, path.rsplit('/').next().unwrap_or(path)],
        )
        .unwrap();
    }

    fn group_of(db: &crate::db::Db, id: &str) -> Option<String> {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT group_id FROM workspaces WHERE id=?1",
            rusqlite::params![id],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// Mirrors the real upgrade: the new app already has one user-made group
    /// with a stale settings-map assignment, the legacy app has three groups
    /// and per-workspace `settings.groupId` rows.
    #[test]
    fn legacy_group_import_merges_and_assigns() {
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
        insert_workspace(&db, "ws-new", "/repos/desktop-cc-gui");
        insert_workspace(&db, "ws-jb", "/repos/jetbrains-cc-gui");
        insert_workspace(&db, "ws-free", "/repos/sub2api");

        std::fs::write(
            scratch.path("settings.json"),
            r#"{
                "theme": "system",
                "workspaceGroups": [{"id": "g-new", "name": "测试", "sortOrder": 0}],
                "workspaceGroupAssignments": {"ws-new": "g-new"},
                "claudeBin": null
            }"#,
        )
        .unwrap();
        std::fs::write(
            scratch.path("legacy-settings.json"),
            r#"{
                "workspaceGroups": [
                    {"id": "g-oss", "name": "开源项目", "sortOrder": 0, "copiesFolder": null},
                    {"id": "g-relay", "name": "中转站项目", "sortOrder": 1, "copiesFolder": "/copies"},
                    {"id": "g-knowledge", "name": "知识项目", "sortOrder": 2, "copiesFolder": null}
                ]
            }"#,
        )
        .unwrap();
        std::fs::write(
            scratch.path("legacy-workspaces.json"),
            r#"[
                {"path": "/repos/desktop-cc-gui", "settings": {"groupId": "g-oss"}},
                {"path": "/repos/jetbrains-cc-gui", "settings": {"groupId": "g-oss"}},
                {"path": "/repos/sub2api", "settings": {"groupId": "g-relay"}},
                {"path": "/repos/unknown", "settings": {"groupId": "g-dangling"}}
            ]"#,
        )
        .unwrap();

        import_legacy_groups_from(
            &db,
            &scratch.path("settings.json"),
            &scratch.path("legacy-settings.json"),
            &scratch.path("legacy-workspaces.json"),
        )
        .unwrap();

        let merged: Value =
            serde_json::from_str(&std::fs::read_to_string(scratch.path("settings.json")).unwrap())
                .unwrap();
        // Obsolete key stripped, unrelated keys preserved.
        assert!(merged.get("workspaceGroupAssignments").is_none());
        assert_eq!(merged.get("theme").and_then(Value::as_str), Some("system"));
        assert!(merged.get("claudeBin").is_some());
        let groups = merged
            .get("workspaceGroups")
            .and_then(Value::as_array)
            .unwrap();
        // Existing group untouched; legacy groups appended in legacy order,
        // keeping their ids and copiesFolder.
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0]["id"], "g-new");
        assert_eq!(groups[0]["sortOrder"], 0);
        assert_eq!(groups[1]["id"], "g-oss");
        assert_eq!(groups[1]["sortOrder"], 1);
        assert_eq!(groups[2]["id"], "g-relay");
        assert_eq!(groups[2]["copiesFolder"], "/copies");
        assert_eq!(groups[3]["id"], "g-knowledge");

        // The explicit new-app assignment wins over the legacy one; legacy
        // fills the rest; dangling group ids are skipped.
        assert_eq!(group_of(&db, "ws-new").as_deref(), Some("g-new"));
        assert_eq!(group_of(&db, "ws-jb").as_deref(), Some("g-oss"));
        assert_eq!(group_of(&db, "ws-free").as_deref(), Some("g-relay"));
    }

    /// A name collision adopts the existing group, and legacy assignments to
    /// it still resolve.
    #[test]
    fn legacy_group_import_dedupes_by_name() {
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
        insert_workspace(&db, "ws-1", "/repos/a");
        std::fs::write(
            scratch.path("settings.json"),
            r#"{"workspaceGroups": [{"id": "g-existing", "name": "开源项目", "sortOrder": 0}]}"#,
        )
        .unwrap();
        std::fs::write(
            scratch.path("legacy-settings.json"),
            r#"{"workspaceGroups": [{"id": "g-legacy", "name": "开源项目", "sortOrder": 0}]}"#,
        )
        .unwrap();
        std::fs::write(
            scratch.path("legacy-workspaces.json"),
            r#"[{"path": "/repos/a", "settings": {"groupId": "g-legacy"}}]"#,
        )
        .unwrap();

        import_legacy_groups_from(
            &db,
            &scratch.path("settings.json"),
            &scratch.path("legacy-settings.json"),
            &scratch.path("legacy-workspaces.json"),
        )
        .unwrap();

        let merged: Value =
            serde_json::from_str(&std::fs::read_to_string(scratch.path("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            merged
                .get("workspaceGroups")
                .and_then(Value::as_array)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(group_of(&db, "ws-1").as_deref(), Some("g-existing"));
    }

    /// Fresh machine: no legacy files, no settings file — nothing is created.
    #[test]
    fn legacy_group_import_noop_without_legacy() {
        let scratch = Scratch::new();
        let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
        import_legacy_groups_from(
            &db,
            &scratch.path("settings.json"),
            &scratch.path("missing-settings.json"),
            &scratch.path("missing-workspaces.json"),
        )
        .unwrap();
        assert!(!scratch.path("settings.json").exists());
    }

    #[test]
    fn legacy_relay_switch_is_discarded_when_settings_are_saved() {
        let scratch = Scratch::new();
        let path = scratch.path("settings.json");
        for enabled in [true, false] {
            let mut settings: AppSettings = serde_json::from_value(serde_json::json!({
                "webRelayOn": enabled,
                "webRelayUnattended": enabled,
                "webRelayUrl": "https://relay.example",
                "webRelayKey": "SAVED_KEY"
            }))
            .unwrap();

            persist_settings_to(&mut settings, &path).unwrap();
            let saved: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert!(saved.get("webRelayOn").is_none(), "the switch is session-only");
            assert_eq!(
                saved["webRelayUnattended"].as_bool(),
                Some(enabled),
                "无人值守 is a setting and round-trips"
            );
            assert_eq!(saved["webRelayUrl"], "https://relay.example");
            assert_eq!(saved["webRelayKey"], "SAVED_KEY");
        }
    }

    #[test]
    fn committed_settings_warning_is_distinct_from_precommit_failure() {
        let scratch = Scratch::new();
        let path = scratch.path("settings.json");
        let missing_bin = scratch.path("missing-claude");
        let mut settings = AppSettings {
            web_relay_url: Some("https://relay.example".to_string()),
            web_relay_key: Some("SAVED_KEY".to_string()),
            ..AppSettings::default()
        };
        settings.bin_overrides.insert(
            "claudeBin".to_string(),
            Value::String(missing_bin.to_string_lossy().into_owned()),
        );

        let warning = persist_settings_to(&mut settings, &path)
            .expect("a rejected binary is a committed warning")
            .expect("the rejected field is reported");
        assert!(warning.contains("claudeBin"));
        let saved: AppSettings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(!saved.bin_overrides.contains_key("claudeBin"));
        assert_eq!(
            saved.web_relay_url.as_deref(),
            Some("https://relay.example"),
            "the committed relay address survives the warning"
        );
        assert_eq!(saved.web_relay_key.as_deref(), Some("SAVED_KEY"));
    }

    #[test]
    fn titlebar_defaults_to_native_and_round_trips() {
        assert_eq!(AppSettings::default().titlebar, "native");
        let parsed: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(
            parsed.titlebar, "native",
            "旧设置文件没有 titlebar 字段 → 视为 native，不能崩"
        );
        let mac: AppSettings = serde_json::from_str(r#"{"titlebar":"mac"}"#).unwrap();
        assert_eq!(mac.titlebar, "mac");
        assert!(serde_json::to_string(&mac)
            .unwrap()
            .contains("\"titlebar\":\"mac\""));
    }

    /// 宽幕布（设置 → 通用 → 外观）：缺字段 / false 都是默认列宽，true 才会占满窗格，
    /// 且 camelCase 键名要能往返（前端 `AppSettings.chatWideLayout` 直接读写）。
    #[test]
    fn chat_wide_layout_defaults_to_narrow_and_round_trips() {
        assert_eq!(AppSettings::default().chat_wide_layout, None);
        let parsed: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(
            parsed.chat_wide_layout, None,
            "旧设置文件没有 chatWideLayout → 保持默认列宽，不能崩"
        );
        let wide: AppSettings = serde_json::from_str(r#"{"chatWideLayout":true}"#).unwrap();
        assert_eq!(wide.chat_wide_layout, Some(true));
        assert!(serde_json::to_string(&wide)
            .unwrap()
            .contains("\"chatWideLayout\":true"));
        let narrow: AppSettings = serde_json::from_str(r#"{"chatWideLayout":false}"#).unwrap();
        assert_eq!(narrow.chat_wide_layout, Some(false));
    }

    /// 始终显示回复明细（设置 → 通用 → 行为）：缺字段 / false 都是悬停显示，
    /// true 才常驻显示；camelCase 键名要能往返。
    #[test]
    fn always_show_reply_details_defaults_to_hover_and_round_trips() {
        assert_eq!(AppSettings::default().always_show_reply_details, None);
        let parsed: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(
            parsed.always_show_reply_details, None,
            "旧设置文件没有 alwaysShowReplyDetails → 保持悬停显形，不能崩"
        );
        let always: AppSettings =
            serde_json::from_str(r#"{"alwaysShowReplyDetails":true}"#).unwrap();
        assert_eq!(always.always_show_reply_details, Some(true));
        assert!(serde_json::to_string(&always)
            .unwrap()
            .contains("\"alwaysShowReplyDetails\":true"));
        let hover: AppSettings =
            serde_json::from_str(r#"{"alwaysShowReplyDetails":false}"#).unwrap();
        assert_eq!(hover.always_show_reply_details, Some(false));
    }
    /// 文件树隐藏 Git 忽略项（设置 → 通用 → 行为）：缺字段 / false 都是照常列出
    /// （浅色显示），true 才隐藏；camelCase 键名要能往返。
    #[test]
    fn file_tree_hide_ignored_defaults_to_shown_and_round_trips() {
        assert_eq!(AppSettings::default().file_tree_hide_ignored, None);
        let parsed: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(
            parsed.file_tree_hide_ignored, None,
            "旧设置文件没有 fileTreeHideIgnored → 照常显示忽略项，不能崩"
        );
        let hide: AppSettings =
            serde_json::from_str(r#"{"fileTreeHideIgnored":true}"#).unwrap();
        assert_eq!(hide.file_tree_hide_ignored, Some(true));
        assert!(serde_json::to_string(&hide)
            .unwrap()
            .contains("\"fileTreeHideIgnored\":true"));
    }

    #[test]
    fn font_fields_default_to_bundled_and_round_trip_camel_case() {
        let parsed: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(
            parsed.font_family, "",
            "旧设置文件没有 fontFamily 字段 → 视为内置字体，不能崩"
        );
        assert_eq!(parsed.font_file, "");
        assert_eq!(parsed.ui_font_size, 16);
        assert_eq!(parsed.content_font_size, 14);
        assert_eq!(parsed.code_font_size, 13);
        assert_eq!(parsed.ui_font_weight, "standard");
        assert_eq!(parsed.code_font_family, "");
        assert_eq!(parsed.code_font_file, "");
        let custom: AppSettings = serde_json::from_str(
            r#"{"fontFamily":"custom","fontFile":"/tmp/My Font.ttf","codeFontFamily":"system","uiFontSize":18,"contentFontSize":20,"codeFontSize":15,"uiFontWeight":"medium"}"#,
        )
        .unwrap();
        assert_eq!(custom.font_family, "custom");
        assert_eq!(custom.ui_font_size, 18);
        assert_eq!(custom.content_font_size, 20);
        assert_eq!(custom.code_font_size, 15);
        assert_eq!(custom.ui_font_weight, "medium");
        assert_eq!(custom.font_file, "/tmp/My Font.ttf");
        assert_eq!(custom.code_font_family, "system");
        let json = serde_json::to_string(&custom).unwrap();
        assert!(json.contains("\"uiFontSize\":18"));
        assert!(json.contains("\"uiFontWeight\":\"medium\""));
        assert!(json.contains("\"fontFamily\":\"custom\""));
        assert!(json.contains("\"fontFile\":\"/tmp/My Font.ttf\""));
        assert!(json.contains("\"codeFontFamily\":\"system\""));
    }

    #[test]
    fn invalid_proxy_is_reported_before_settings_are_committed() {
        let scratch = Scratch::new();
        let path = scratch.path("settings.json");
        let mut settings = AppSettings {
            system_proxy_enabled: true,
            system_proxy_url: Some("file:///not-a-network-proxy".to_string()),
            ..AppSettings::default()
        };

        let error = persist_settings_to(&mut settings, &path).unwrap_err();
        assert!(error.contains("unsupported scheme"));
        assert!(
            !path.exists(),
            "pre-commit validation must not write settings"
        );
    }

    /// The key box shows `--------` while authorization is off; a placeholder
    /// (or an empty field, or no configured key at all) must never pair.
    #[test]
    fn pairing_key_rejects_placeholders() {
        assert!(pairing_key_matches("BCDF2345", "bcdf2345"));
        assert!(!pairing_key_matches("BCDF2345", "--------"));
        assert!(!pairing_key_matches("BCDF2345", ""));
        assert!(!pairing_key_matches("", "--------"));
        assert!(!pairing_key_matches("", ""));
        assert!(!pairing_key_matches("BCDF2345", "BCDF2346"));
    }

    #[test]
    fn home_override_expands_tilde_and_rejects_temp() {
        // Tilde expansion is race-safe to assert directly: parallel scanner
        // tests mutate HOME, so validating `~/...` here can spuriously hit
        // the temp-root rejection.
        let expanded = crate::open_app::expand_user_path("~/.codex-cli").unwrap();
        assert!(expanded.is_absolute());
        assert!(expanded.ends_with(".codex-cli"));

        // A fixed absolute path outside any temp root validates as-is.
        let ok = if cfg!(windows) {
            r"C:\ccgui-codex-home-probe"
        } else {
            "/opt/ccgui-codex-home-probe"
        };
        assert_eq!(
            validate_home_override(ok).unwrap(),
            std::path::PathBuf::from(ok)
        );
        assert!(validate_home_override("/tmp/codex-home").is_err());
        assert!(validate_home_override("relative/codex").is_err());
    }

    /// The property the relay's whole gate rests on: a code opens exactly one
    /// pairing. The second device replaying the same string must be turned
    /// away, and the switch being off must admit nobody at all.
    #[test]
    fn a_pairing_key_is_spent_by_the_first_device() {
        let mut settings = AppSettings {
            web_auth_enabled: true,
            web_auth_key: Some("BCDF2345".to_string()),
            ..AppSettings::default()
        };

        assert!(
            spend_pair_key(&mut settings, "bcdf2345"),
            "the first device pairs"
        );
        let fresh = settings.web_auth_key.clone().unwrap();
        assert_ne!(fresh, "BCDF2345", "pairing mints a new code");
        assert!(
            !spend_pair_key(&mut settings, "BCDF2345"),
            "the spent code never pairs a second device"
        );
        assert_eq!(
            settings.web_auth_key.as_deref(),
            Some(fresh.as_str()),
            "a rejected attempt leaves the live code alone"
        );

        settings.web_auth_enabled = false;
        assert!(
            !spend_pair_key(&mut settings, &fresh),
            "with the switch off there is nothing to pair with"
        );
    }

    #[test]
    fn system_theme_never_pins_the_native_window() {
        // "system" must reach tao as None so the window keeps following the OS;
        // pinning either scheme is what froze 跟随系统 to dark on Windows
        // (issue #1553). Each explicit mode pins exactly itself.
        assert_eq!(preferred_window_theme("system"), None);
        assert_eq!(preferred_window_theme("dark"), Some(tauri::Theme::Dark));
        assert_eq!(preferred_window_theme("light"), Some(tauri::Theme::Light));
        // Unknown values follow the OS instead of freezing a scheme.
        assert_eq!(preferred_window_theme(""), None);
    }
}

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
