use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bots (智能体 v2): a long-lived assistant = identity + SOUL + AGENTS +
/// capabilities + runtime + memory config. Storage is one directory per bot
/// under `~/.ccgui-next/bots/<id>/`:
///
///   bot.json    everything except the two prose fields
///   SOUL.md     人格 (migrated from the v1 agent prompt)
///   AGENTS.md   工作规则
///
/// Files, not one blob, so a user can read and edit a bot with an editor of
/// their choice — the product promise is "Bot 只是一组配置，没有魔法".
///
/// Migration is two-step and idempotent: the v1 app's `~/.ccgui/agent.json`
/// is imported into the v1 store (`agents.json`) by `import_legacy_agents_once`
/// exactly as before, then `migrate_agents_once` turns every entry of that
/// store into a bot directory, keeps a `.bak` of the original, and records a
/// flag in the app db so a bot deleted in v2 is never resurrected.

// ---------------------------------------------------------------- model ---

/// Bot avatar. The generated ("paper") look is a BoardUI agent-avatar config:
/// one of nine fold shapes, one of sixteen expressions, and an HSL colour.
/// Only the fields a user can pick are stored — the engine fills the rest from
/// its own defaults, so adding engine fields later does not force a migration.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BotAvatar {
    /// "generated" (paper avatar), "emoji", or "image".
    #[serde(rename = "type")]
    pub kind: String,
    /// emoji glyph (type=emoji) or image file name inside the bot dir.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// One of the nine paper silhouettes (slender, pocket, petal, flower,
    /// star, heart, cloud, diamond, shield).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fold_shape: Option<String>,
    /// One of the sixteen expressions of the emotion wheel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eyes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hue: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturation: Option<f64>,
    /// Custom lightness; presets leave it unset (the engine's paper default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lightness: Option<f64>,
    // ---- legacy, read-only ----------------------------------------------
    // The first pass at this feature stored `shape` / `color` / `face`. They
    // are read so an avatar picked then still resolves (the frontend folds
    // them into the fields above) and never written back.
    #[serde(default, skip_serializing)]
    pub shape: Option<String>,
    #[serde(default, skip_serializing)]
    pub color: Option<String>,
    #[serde(default, skip_serializing)]
    pub face: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BotCapabilities {
    /// Skill names enabled for this bot; `["*"]` means "every skill".
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub mcp_servers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BotRuntime {
    /// "direct" | "claude-code" | "codex".
    pub kind: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// "ask" | "auto-safe" | "full".
    pub permission_mode: String,
}

impl Default for BotRuntime {
    fn default() -> Self {
        Self {
            kind: "direct".to_string(),
            model: None,
            cwd: None,
            extra_args: Vec::new(),
            permission_mode: "ask".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BotMemoryConfig {
    pub enabled: bool,
    pub write_approval: bool,
    pub memory_char_limit: u32,
    pub review_enabled: bool,
    pub review_every_n_turns: u32,
}

impl Default for BotMemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            write_approval: false,
            memory_char_limit: 2200,
            review_enabled: true,
            review_every_n_turns: 5,
        }
    }
}

/// Everything except `soul` / `instructions`, which live in their own files.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BotMeta {
    id: String,
    slug: String,
    name: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    avatar: BotAvatar,
    #[serde(default)]
    capabilities: BotCapabilities,
    #[serde(default)]
    runtime: BotRuntime,
    #[serde(default)]
    memory: BotMemoryConfig,
    /// "custom" | "builtin".
    source: String,
    #[serde(default)]
    builtin_id: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    hidden: bool,
    schema_version: u32,
    created_at: u64,
    updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bot {
    pub id: String,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub avatar: BotAvatar,
    pub soul: String,
    pub instructions: String,
    pub capabilities: BotCapabilities,
    pub runtime: BotRuntime,
    pub memory: BotMemoryConfig,
    pub source: String,
    #[serde(default)]
    pub builtin_id: Option<String>,
    pub pinned: bool,
    pub hidden: bool,
    pub schema_version: u32,
    pub created_at: u64,
    pub updated_at: u64,
}

impl Bot {
    /// The fields a user may write. Identity (`id`), provenance and the
    /// timestamps stay under the backend's control.
    fn meta(&self) -> BotMeta {
        BotMeta {
            id: self.id.clone(),
            slug: self.slug.clone(),
            name: self.name.clone(),
            title: self.title.clone(),
            description: self.description.clone(),
            avatar: self.avatar.clone(),
            capabilities: self.capabilities.clone(),
            runtime: self.runtime.clone(),
            memory: self.memory.clone(),
            source: self.source.clone(),
            builtin_id: self.builtin_id.clone(),
            pinned: self.pinned,
            hidden: self.hidden,
            schema_version: self.schema_version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Patch payload for `bot_update`: every field optional, absent = unchanged.
/// Strings use `Some("")` to clear (normalized to `None`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotPatch {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub avatar: Option<BotAvatar>,
    #[serde(default)]
    pub soul: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub capabilities: Option<BotCapabilities>,
    #[serde(default)]
    pub runtime: Option<BotRuntime>,
    #[serde(default)]
    pub memory: Option<BotMemoryConfig>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub hidden: Option<bool>,
}

/// Row written by `bot_create` / the migration, before prose is attached.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotCreate {
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub avatar: Option<BotAvatar>,
    #[serde(default)]
    pub soul: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub builtin_id: Option<String>,
}

const SCHEMA_VERSION: u32 = 1;
const MAX_NAME_CHARS: usize = 64;
const MAX_TITLE_CHARS: usize = 48;
const MAX_DESCRIPTION_CHARS: usize = 200;
const MAX_PROSE_CHARS: usize = 100_000;
const SLUG_MAX_CHARS: usize = 48;

const SOUL_FILE: &str = "SOUL.md";
const INSTRUCTIONS_FILE: &str = "AGENTS.md";
const META_FILE: &str = "bot.json";

// ----------------------------------------------------------------- paths ---

fn bots_dir() -> PathBuf {
    crate::paths::app_home().join("bots")
}

fn bot_dir(root: &Path, id: &str) -> PathBuf {
    root.join(id)
}

/// v1 store: one JSON file holding every agent.
fn agents_file() -> PathBuf {
    crate::paths::app_home().join("agents.json")
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

mod migration;
mod validation;

pub use migration::{import_legacy_app_agents_once, migrate_agents_once};
use validation::*;

// ------------------------------------------------------------------ I/O ---

fn read_meta(path: &Path) -> Result<Option<BotMeta>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    if content.trim().is_empty() {
        return Ok(None);
    }
    match serde_json::from_str::<BotMeta>(&content) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) => {
            eprintln!("[bots] corrupt {}, skipping: {e}", path.display());
            Ok(None)
        }
    }
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn load_bot(dir: &Path) -> Result<Option<Bot>, String> {
    let Some(meta) = read_meta(&dir.join(META_FILE))? else {
        return Ok(None);
    };
    Ok(Some(Bot {
        id: meta.id,
        slug: meta.slug,
        name: meta.name,
        title: meta.title,
        description: meta.description,
        avatar: meta.avatar,
        soul: read_text(&dir.join(SOUL_FILE)),
        instructions: read_text(&dir.join(INSTRUCTIONS_FILE)),
        capabilities: meta.capabilities,
        runtime: meta.runtime,
        memory: meta.memory,
        source: meta.source,
        builtin_id: meta.builtin_id,
        pinned: meta.pinned,
        hidden: meta.hidden,
        schema_version: meta.schema_version,
        created_at: meta.created_at,
        updated_at: meta.updated_at,
    }))
}

fn write_bot(root: &Path, bot: &Bot) -> Result<(), String> {
    let dir = bot_dir(root, &bot.id);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    let meta = serde_json::to_string_pretty(&bot.meta())
        .map_err(|e| format!("Failed to serialize bot: {e}"))?;
    std::fs::write(dir.join(META_FILE), format!("{meta}\n"))
        .map_err(|e| format!("Failed to write {META_FILE}: {e}"))?;
    // Prose files are always written, even when empty: an empty SOUL.md is a
    // legible "nothing here yet" for someone browsing the folder.
    std::fs::write(dir.join(SOUL_FILE), &bot.soul)
        .map_err(|e| format!("Failed to write {SOUL_FILE}: {e}"))?;
    std::fs::write(dir.join(INSTRUCTIONS_FILE), &bot.instructions)
        .map_err(|e| format!("Failed to write {INSTRUCTIONS_FILE}: {e}"))?;
    Ok(())
}

fn list_bots_in(root: &Path) -> Result<Vec<Bot>, String> {
    let mut bots = Vec::new();
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(bots),
        Err(e) => return Err(format!("Failed to read {}: {e}", root.display())),
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        match load_bot(&dir) {
            Ok(Some(bot)) => bots.push(bot),
            // A half-written directory (crash mid-create) is skipped rather
            // than failing the whole list: the picker degrades, it doesn't die.
            Ok(None) => {}
            Err(e) => eprintln!("[bots] {}: {e}", dir.display()),
        }
    }
    // Pinned first, then most recently updated — the order the list and the
    // `#` picker both show.
    bots.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then(b.updated_at.cmp(&a.updated_at))
            .then(a.name.cmp(&b.name))
    });
    Ok(bots)
}

fn unique_slug(root: &Path, wanted: &str, ignore_id: Option<&str>) -> Result<String, String> {
    let taken: Vec<String> = list_bots_in(root)?
        .into_iter()
        .filter(|b| Some(b.id.as_str()) != ignore_id)
        .map(|b| b.slug)
        .collect();
    if !taken.iter().any(|s| s == wanted) {
        return Ok(wanted.to_string());
    }
    for n in 2..10_000 {
        let candidate = format!("{wanted}-{n}");
        if !taken.iter().any(|s| s == &candidate) {
            return Ok(candidate);
        }
    }
    Err("Could not find a free bot slug".to_string())
}

// ------------------------------------------------------------------ CRUD ---

fn new_bot(id: String, slug: String, input: BotCreate) -> Result<Bot, String> {
    let name = validate_name(&input.name)?;
    let now = now_millis();
    Ok(Bot {
        id,
        slug,
        name,
        title: validate_optional(input.title, MAX_TITLE_CHARS, "title")?,
        description: validate_optional(input.description, MAX_DESCRIPTION_CHARS, "description")?,
        avatar: validate_avatar(&input.avatar.unwrap_or_default())?,
        soul: validate_prose(input.soul)?,
        instructions: validate_prose(input.instructions)?,
        capabilities: BotCapabilities::default(),
        runtime: BotRuntime::default(),
        memory: BotMemoryConfig::default(),
        source: match input.source.as_deref() {
            Some("builtin") => "builtin".to_string(),
            _ => "custom".to_string(),
        },
        builtin_id: input.builtin_id,
        pinned: false,
        hidden: false,
        schema_version: SCHEMA_VERSION,
        created_at: now,
        updated_at: now,
    })
}

fn bot_list_blocking() -> Result<Vec<Bot>, String> {
    list_bots_in(&bots_dir())
}

fn bot_create_blocking(input: BotCreate) -> Result<Bot, String> {
    let root = bots_dir();
    let id = uuid::Uuid::new_v4().to_string();
    let base = match input.slug.as_deref() {
        Some(slug) if !slug.trim().is_empty() => validate_slug(slug)?,
        _ => slug_base(&input.name, &id),
    };
    let slug = unique_slug(&root, &base, None)?;
    let bot = new_bot(id, slug, input)?;
    write_bot(&root, &bot)?;
    Ok(bot)
}

fn bot_update_blocking(id: String, patch: BotPatch) -> Result<Option<Bot>, String> {
    let root = bots_dir();
    let dir = bot_dir(&root, &id);
    let Some(mut bot) = load_bot(&dir)? else {
        return Ok(None);
    };
    if let Some(name) = patch.name {
        bot.name = validate_name(&name)?;
    }
    if let Some(slug) = patch.slug {
        let wanted = validate_slug(&slug)?;
        bot.slug = unique_slug(&root, &wanted, Some(&id))?;
    }
    if let Some(title) = patch.title {
        bot.title = validate_optional(Some(title), MAX_TITLE_CHARS, "title")?;
    }
    if let Some(description) = patch.description {
        bot.description =
            validate_optional(Some(description), MAX_DESCRIPTION_CHARS, "description")?;
    }
    if let Some(avatar) = patch.avatar {
        bot.avatar = validate_avatar(&avatar)?;
    }
    if let Some(soul) = patch.soul {
        bot.soul = validate_prose(Some(soul))?;
    }
    if let Some(instructions) = patch.instructions {
        bot.instructions = validate_prose(Some(instructions))?;
    }
    if let Some(capabilities) = patch.capabilities {
        bot.capabilities = sanitize_capabilities(&capabilities);
    }
    if let Some(runtime) = patch.runtime {
        bot.runtime = validate_runtime(&runtime)?;
    }
    if let Some(memory) = patch.memory {
        bot.memory = BotMemoryConfig {
            enabled: memory.enabled,
            write_approval: memory.write_approval,
            memory_char_limit: memory.memory_char_limit.clamp(200, 20_000),
            review_enabled: memory.review_enabled,
            review_every_n_turns: memory.review_every_n_turns.clamp(1, 100),
        };
    }
    if let Some(pinned) = patch.pinned {
        bot.pinned = pinned;
    }
    if let Some(hidden) = patch.hidden {
        bot.hidden = hidden;
    }
    bot.updated_at = now_millis();
    write_bot(&root, &bot)?;
    Ok(Some(bot))
}

/// 一个 Bot 的 MEMORY 字数上限（memory.rs 的写入闸与注入用量共用）。Bot 已删
/// 或配置损坏时返回 None，调用方退回默认值——在跑的会话不该因为用户删了
/// Bot 而让记忆工具突然失效。
pub(crate) fn memory_char_limit(id: &str) -> Option<usize> {
    let bot = load_bot(&bot_dir(&bots_dir(), id)).ok().flatten()?;
    Some(bot.memory.memory_char_limit as usize).filter(|limit| *limit > 0)
}

/// 这个 Bot 是否要求记忆写入先审批（memory/pending.rs 的写入闸）。Bot 已删
/// 或配置读不到时按默认（不审批）处理：会话还在跑，工具不该因为主人删了 Bot
/// 变得不可用；面板手动写入本来就不走审批。
pub(crate) fn memory_write_approval(id: &str) -> bool {
    load_bot(&bot_dir(&bots_dir(), id))
        .ok()
        .flatten()
        .is_some_and(|bot| bot.memory.write_approval)
}

/// 这个 Bot 是否参与后台复盘（记忆开着、复盘也开着）。前端按它决定要不要
/// 发起 `memory_review`，命令层再查一次（界面可能拿着过期配置）。Bot 已删时
/// false。
pub(crate) fn memory_review_enabled(id: &str) -> bool {
    load_bot(&bot_dir(&bots_dir(), id))
        .ok()
        .flatten()
        .is_some_and(|bot| bot.memory.enabled && bot.memory.review_enabled)
}

fn bot_delete_blocking(id: String) -> Result<bool, String> {
    let root = bots_dir();
    let dir = bot_dir(&root, &id);
    if !dir.is_dir() {
        return Ok(false);
    }
    // The folder holds user prose; move it to the OS trash instead of
    // unlinking so a mis-click is recoverable.
    match crate::files::move_to_trash(&dir) {
        Ok(()) => Ok(true),
        Err(e) => {
            eprintln!(
                "[bots] trash {} failed ({e}); removing permanently",
                dir.display()
            );
            std::fs::remove_dir_all(&dir)
                .map_err(|e| format!("Failed to delete {}: {e}", dir.display()))?;
            Ok(true)
        }
    }
}

/// Copy a bot (custom or built-in) into a new custom row. Skills / runtime /
/// memory come along; provenance does not (the copy is the user's).
fn bot_duplicate_blocking(id: String) -> Result<Option<Bot>, String> {
    let root = bots_dir();
    let Some(source) = load_bot(&bot_dir(&root, &id))? else {
        return Ok(None);
    };
    let new_id = uuid::Uuid::new_v4().to_string();
    let name = format!("{} 副本", source.name);
    let name = name.chars().take(MAX_NAME_CHARS).collect::<String>();
    let slug = unique_slug(&root, &slug_base(&name, &new_id), None)?;
    let now = now_millis();
    let bot = Bot {
        id: new_id,
        slug,
        name,
        title: source.title.clone(),
        description: source.description.clone(),
        avatar: source.avatar.clone(),
        soul: source.soul.clone(),
        instructions: source.instructions.clone(),
        capabilities: source.capabilities.clone(),
        runtime: source.runtime.clone(),
        memory: source.memory.clone(),
        source: "custom".to_string(),
        builtin_id: None,
        pinned: false,
        hidden: false,
        schema_version: SCHEMA_VERSION,
        created_at: now,
        updated_at: now,
    };
    write_bot(&root, &bot)?;
    Ok(Some(bot))
}

// -------------------------------------------------------------- commands ---

#[tauri::command]
pub async fn bot_list() -> Result<Vec<Bot>, String> {
    tauri::async_runtime::spawn_blocking(bot_list_blocking)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn bot_create(input: BotCreate) -> Result<Bot, String> {
    tauri::async_runtime::spawn_blocking(move || bot_create_blocking(input))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn bot_update(id: String, patch: BotPatch) -> Result<Option<Bot>, String> {
    tauri::async_runtime::spawn_blocking(move || bot_update_blocking(id, patch))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn bot_delete(
    db: tauri::State<'_, std::sync::Arc<crate::db::Db>>,
    id: String,
) -> Result<bool, String> {
    let deleted = tauri::async_runtime::spawn_blocking({
        let id = id.clone();
        move || bot_delete_blocking(id)
    })
    .await
    .map_err(|e| e.to_string())??;
    // The folder is already in the trash; a failed cleanup must not turn that
    // into an error. Without this the bot's MEMORY rows would outlive every
    // entry point that could show or delete them (USER is global, untouched).
    if deleted {
        if let Err(error) = crate::memory::forget_bot(&db, &id) {
            eprintln!("[memory] forget_bot({id}) failed: {}", error.message);
        }
    }
    Ok(deleted)
}

#[tauri::command]
pub async fn bot_duplicate(id: String) -> Result<Option<Bot>, String> {
    tauri::async_runtime::spawn_blocking(move || bot_duplicate_blocking(id))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;
