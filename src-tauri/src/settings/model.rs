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
    /// 原生下一句预测，缺省关闭；仅用于用户主动发送的聊天回合。
    #[serde(default)]
    pub prompt_suggestions: Option<bool>,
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
pub(super) fn normalize_pet_settings(settings: &mut AppSettings) {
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

impl Default for AppSettings {
    fn default() -> Self {
        let mut default_efforts = HashMap::new();
        // 为所有引擎设置默认推理强度为 "medium"
        for engine in &[
            "claude",
            "pi",
            "omp",
            "agy",
            "codex",
            "grok",
            "opencode",
            "kimi",
            "dsh",
            "qoder",
            "qoder-cn",
            "minimax",
            "codebuddy",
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
            prompt_suggestions: None,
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
pub(super) fn bin_override_key(engine: &str) -> String {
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
