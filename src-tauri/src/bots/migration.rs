use super::*;

// -------------------------------------------------------------- migration ---

/// v1 store shape (`agents.json`): a flat list of {id, name, prompt, icon}.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct LegacyAgent {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    created_at: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AgentStoreV1 {
    #[serde(default)]
    agents: Vec<LegacyAgent>,
}

/// v1 icon → avatar. Emoji glyphs become an emoji avatar; the legacy ASCII
/// preset ids (`agent-robot-06`) belong to a set this app never had, so they
/// fall back to a generated avatar with a deterministic shape/color derived
/// from the id — every migrated bot still looks distinct.
fn avatar_from_icon(icon: Option<String>, seed: &str) -> BotAvatar {
    let icon = icon
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if let Some(value) = icon {
        if !value.is_ascii() {
            return BotAvatar {
                kind: "emoji".to_string(),
                value: Some(value),
                ..Default::default()
            };
        }
    }
    // Legacy ASCII preset id: a deterministic paper avatar, so a migrated
    // catalog still looks like a set of distinct characters. Shape, hue and
    // expression all come from the id — same id, same look, every launch.
    const HUES: [f64; 9] = [220.0, 181.0, 259.0, 321.0, 0.0, 31.0, 193.0, 78.0, 145.0];
    const SATS: [f64; 9] = [85.0, 49.0, 75.0, 74.0, 78.0, 89.0, 78.0, 72.0, 51.0];
    let eyes = ["neutral", "happy", "curious", "focused", "calm", "thinking"];
    let hash = seed
        .bytes()
        .fold(7u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
    let pick = (hash % 9) as usize;
    BotAvatar {
        kind: "generated".to_string(),
        value: None,
        fold_shape: Some(FOLD_SHAPES[pick].to_string()),
        eyes: Some(eyes[((hash / 13) % eyes.len() as u64) as usize].to_string()),
        hue: Some(HUES[pick]),
        saturation: Some(SATS[pick]),
        lightness: None,
        ..Default::default()
    }
}

/// Turn the v1 `agents.json` into bot directories. Idempotent in three ways:
/// a db flag (never re-run), a per-id "already exists" check, and a rename of
/// the source file to `.bak` so a second run has nothing to read. Returns the
/// number of bots created.
pub(super) fn migrate_agents_from(
    db: &crate::db::Db,
    source: &Path,
    root: &Path,
) -> Result<usize, String> {
    const FLAG: &str = "agents_to_bots_migration_v1";
    {
        let conn = db.0.lock();
        let done = conn
            .query_row("SELECT value FROM meta WHERE key=?1", [FLAG], |r| {
                r.get::<_, String>(0)
            })
            .ok();
        if done.is_some() {
            return Ok(0);
        }
    }

    let mut created = 0usize;
    if source.is_file() {
        // Keep the original bytes: the migration must never be the reason a
        // user loses data, even if the new store turns out to be unreadable.
        let backup = source.with_extension("json.migrated.bak");
        if !backup.exists() {
            std::fs::copy(source, &backup)
                .map_err(|e| format!("Failed to back up {}: {e}", source.display()))?;
        }
        let content = std::fs::read_to_string(source)
            .map_err(|e| format!("Failed to read {}: {e}", source.display()))?;
        match serde_json::from_str::<AgentStoreV1>(&content) {
            Ok(store) => {
                for agent in store.agents {
                    let Ok(name) = validate_name(&agent.name) else {
                        eprintln!(
                            "[bots] skipping migration of blank-named agent {}",
                            agent.id
                        );
                        continue;
                    };
                    // Legacy ids are uuids; a blank id still gets a row (the
                    // name is the part the user recognizes).
                    let id = if agent.id.trim().is_empty() {
                        uuid::Uuid::new_v4().to_string()
                    } else {
                        agent.id.trim().to_string()
                    };
                    if bot_dir(root, &id).is_dir() {
                        continue;
                    }
                    let slug = unique_slug(root, &slug_base(&name, &id), None)?;
                    let created_at = agent.created_at.unwrap_or_else(now_millis);
                    let avatar = avatar_from_icon(agent.icon, &id);
                    let bot = Bot {
                        id,
                        slug,
                        name,
                        title: None,
                        description: None,
                        avatar,
                        // v1's single prompt is the bot's 人格 (default
                        // decision in the plan: prompt → SOUL).
                        soul: agent.prompt.unwrap_or_default().trim().to_string(),
                        instructions: String::new(),
                        capabilities: BotCapabilities::default(),
                        runtime: BotRuntime::default(),
                        memory: BotMemoryConfig::default(),
                        source: "custom".to_string(),
                        builtin_id: None,
                        pinned: false,
                        hidden: false,
                        schema_version: SCHEMA_VERSION,
                        created_at,
                        updated_at: created_at,
                    };
                    write_bot(root, &bot)?;
                    created += 1;
                }
            }
            Err(e) => {
                // A corrupt v1 store must not block startup; the backup is
                // already on disk for hand repair.
                eprintln!("[bots] cannot parse {}: {e}", source.display());
            }
        }
        // Retire the v1 file so nothing re-reads it, flag or no flag.
        let retired = source.with_extension("json.v1");
        if let Err(e) = std::fs::rename(source, &retired) {
            eprintln!("[bots] could not retire {}: {e}", source.display());
        }
    }

    let conn = db.0.lock();
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, '1')",
        [FLAG],
    )
    .map_err(|e| e.to_string())?;
    Ok(created)
}

pub fn migrate_agents_once(db: &crate::db::Db) -> Result<usize, String> {
    migrate_agents_from(db, &agents_file(), &bots_dir())
}

// -------------------------------------------------- legacy app import ---

/// Legacy desktop-cc-gui agent file (`~/.ccgui/agent.json`): a HashMap keyed
/// by id plus a `selectedAgentId` this app keeps frontend-side.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyAppAgent {
    #[serde(default)]
    id: String,
    name: String,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    created_at: Option<i64>,
}

#[derive(Deserialize)]
struct LegacyAppAgentFile {
    #[serde(default)]
    agents: std::collections::HashMap<String, LegacyAppAgent>,
}

/// One-time import of the *old app's* catalog straight into bots (merge
/// semantics: an id already present is never overwritten, a deleted bot is
/// never resurrected because the flag is set on the first run).
pub fn import_legacy_app_agents_once(db: &crate::db::Db) -> Result<(), String> {
    import_legacy_app_agents_from(db, &crate::paths::legacy_agents_path(), &bots_dir())
}

pub(super) fn import_legacy_app_agents_from(
    db: &crate::db::Db,
    legacy_path: &Path,
    root: &Path,
) -> Result<(), String> {
    const FLAG: &str = "legacy_agents_import_v1";
    {
        let conn = db.0.lock();
        let done = conn
            .query_row("SELECT value FROM meta WHERE key=?1", [FLAG], |r| {
                r.get::<_, String>(0)
            })
            .ok();
        if done.is_some() {
            return Ok(());
        }
    }

    if legacy_path.is_file() {
        let content = std::fs::read_to_string(legacy_path)
            .map_err(|e| format!("read {}: {e}", legacy_path.display()))?;
        let legacy: LegacyAppAgentFile = serde_json::from_str(&content)
            .map_err(|e| format!("parse {}: {e}", legacy_path.display()))?;
        for (key, agent) in legacy.agents {
            let id = if agent.id.trim().is_empty() {
                key
            } else {
                agent.id.trim().to_string()
            };
            let Ok(name) = validate_name(&agent.name) else {
                eprintln!("[bots] skipping invalid legacy agent {id}");
                continue;
            };
            if bot_dir(root, &id).is_dir() {
                continue;
            }
            let slug = unique_slug(root, &slug_base(&name, &id), None)?;
            let created_at = agent
                .created_at
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or_else(now_millis);
            let bot = Bot {
                id,
                slug,
                name,
                title: None,
                description: None,
                avatar: avatar_from_icon(agent.icon, "legacy"),
                soul: agent.prompt.unwrap_or_default().trim().to_string(),
                instructions: String::new(),
                capabilities: BotCapabilities::default(),
                runtime: BotRuntime::default(),
                memory: BotMemoryConfig::default(),
                source: "custom".to_string(),
                builtin_id: None,
                pinned: false,
                hidden: false,
                schema_version: SCHEMA_VERSION,
                created_at,
                updated_at: created_at,
            };
            write_bot(root, &bot)?;
        }
    }

    let conn = db.0.lock();
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, '1')",
        [FLAG],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}
