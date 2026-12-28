use super::migration::{import_legacy_app_agents_from, migrate_agents_from};
use super::*;
use std::fs;

// Tests steer paths::home_dir through HOME (its cfg(test) branch), which
// is process-global — every HOME-mutating test shares the crate-wide lock.
struct ScratchHome {
    dir: PathBuf,
    previous: Option<std::ffi::OsString>,
    _guard: parking_lot::MutexGuard<'static, ()>,
}

impl ScratchHome {
    fn new(name: &str) -> Self {
        let guard = crate::paths::HOME_ENV_LOCK.lock();
        let dir = std::env::temp_dir().join(format!("ccgui-bots-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let previous = std::env::var_os("HOME");
        std::env::set_var("HOME", &dir);
        Self {
            dir,
            previous,
            _guard: guard,
        }
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Scratch dir for migration tests (explicit paths — no HOME steering).
struct ScratchDir(PathBuf);
impl ScratchDir {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("ccgui-bots-migrate-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create(name: &str) -> Bot {
    bot_create_blocking(BotCreate {
        name: name.to_string(),
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn empty_store_lists_nothing() {
    let _home = ScratchHome::new("empty");
    assert!(bot_list_blocking().unwrap().is_empty());
}

#[test]
fn create_writes_three_files_and_round_trips() {
    let _home = ScratchHome::new("roundtrip");
    let bot = bot_create_blocking(BotCreate {
        name: "  太奶  ".to_string(),
        title: Some("耐心的讲解员".to_string()),
        description: Some("先讲结论".to_string()),
        avatar: Some(BotAvatar {
            kind: "emoji".to_string(),
            value: Some("🦊".to_string()),
            ..Default::default()
        }),
        soul: Some("你是太奶。".to_string()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(bot.name, "太奶");
    assert_eq!(bot.soul, "你是太奶。");
    assert_eq!(bot.instructions, "");
    assert_eq!(bot.schema_version, 1);
    assert_eq!(bot.source, "custom");

    let dir = bot_dir(&bots_dir(), &bot.id);
    assert!(dir.join("bot.json").is_file());
    assert!(dir.join("SOUL.md").is_file());
    assert!(dir.join("AGENTS.md").is_file());
    assert_eq!(
        fs::read_to_string(dir.join("SOUL.md")).unwrap(),
        "你是太奶。"
    );

    let list = bot_list_blocking().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, bot.id);
    assert_eq!(list[0].title.as_deref(), Some("耐心的讲解员"));
    assert_eq!(list[0].avatar.kind, "emoji");
    assert_eq!(list[0].avatar.value.as_deref(), Some("🦊"));
}

#[test]
fn update_is_partial_and_timestamped() {
    let _home = ScratchHome::new("update");
    let bot = create("太奶");
    let updated = bot_update_blocking(
        bot.id.clone(),
        BotPatch {
            title: Some("讲解员".to_string()),
            soul: Some("新的人格".to_string()),
            pinned: Some(true),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(updated.title.as_deref(), Some("讲解员"));
    assert_eq!(updated.soul, "新的人格");
    assert_eq!(updated.name, "太奶", "absent fields stay untouched");
    assert!(updated.pinned);
    assert!(updated.updated_at >= bot.updated_at);

    // Some("") clears an optional field.
    let cleared = bot_update_blocking(
        bot.id.clone(),
        BotPatch {
            title: Some("".to_string()),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(cleared.title, None);

    // Unknown id: None, not an error.
    assert!(
        bot_update_blocking("missing".to_string(), BotPatch::default())
            .unwrap()
            .is_none()
    );
}

#[test]
fn delete_removes_the_row() {
    let _home = ScratchHome::new("delete");
    let bot = create("临时");
    assert!(bot_delete_blocking(bot.id.clone()).unwrap());
    assert!(bot_list_blocking().unwrap().is_empty());
    assert!(!bot_delete_blocking(bot.id.clone()).unwrap());
}

#[test]
fn duplicate_copies_content_but_not_provenance() {
    let _home = ScratchHome::new("duplicate");
    let bot = bot_create_blocking(BotCreate {
        name: "内置架构师".to_string(),
        soul: Some("从边界条件开始".to_string()),
        source: Some("builtin".to_string()),
        builtin_id: Some("architect".to_string()),
        ..Default::default()
    })
    .unwrap();
    let copy = bot_duplicate_blocking(bot.id.clone()).unwrap().unwrap();
    assert_ne!(copy.id, bot.id);
    assert_eq!(copy.name, "内置架构师 副本");
    assert_eq!(copy.soul, "从边界条件开始");
    assert_eq!(copy.source, "custom");
    assert_eq!(copy.builtin_id, None);
    assert_eq!(bot_list_blocking().unwrap().len(), 2);
    assert!(bot_duplicate_blocking("missing".to_string())
        .unwrap()
        .is_none());
}

#[test]
fn slugs_are_unique_and_survive_non_ascii_names() {
    let _home = ScratchHome::new("slug");
    let first = create("Code Reviewer");
    let second = create("Code Reviewer");
    assert_eq!(first.slug, "code-reviewer");
    assert_eq!(second.slug, "code-reviewer-2");

    // A pure-Chinese name has no ASCII source: the slug falls back to an
    // id-derived placeholder rather than being empty.
    let third = create("太奶");
    assert!(third.slug.starts_with("bot-"), "got {}", third.slug);

    // An explicit slug wins, and stays unique.
    let fourth = bot_create_blocking(BotCreate {
        name: "数据侦探".to_string(),
        slug: Some("Tan-Tai".to_string()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(fourth.slug, "tan-tai");
    let fifth = bot_create_blocking(BotCreate {
        name: "数据侦探".to_string(),
        slug: Some("tan-tai".to_string()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(fifth.slug, "tan-tai-2");

    assert!(bot_create_blocking(BotCreate {
        name: "bad slug".to_string(),
        slug: Some("有中文".to_string()),
        ..Default::default()
    })
    .is_err());
}

#[test]
fn validation_limits() {
    let _home = ScratchHome::new("validate");
    assert!(bot_create_blocking(BotCreate::default()).is_err());
    assert!(bot_create_blocking(BotCreate {
        name: "a".repeat(MAX_NAME_CHARS + 1),
        ..Default::default()
    })
    .is_err());
    assert!(bot_create_blocking(BotCreate {
        name: "ok".to_string(),
        soul: Some("p".repeat(MAX_PROSE_CHARS + 1)),
        ..Default::default()
    })
    .is_err());
    // Over-long optionals are errors, not silent truncation.
    let bot = create("ok");
    assert!(bot_update_blocking(
        bot.id.clone(),
        BotPatch {
            description: Some("d".repeat(MAX_DESCRIPTION_CHARS + 1)),
            ..Default::default()
        }
    )
    .is_err());
}

#[test]
fn avatar_and_runtime_normalize() {
    let _home = ScratchHome::new("normalize");
    // An emoji avatar with no glyph degrades to generated instead of
    // producing a row the UI cannot render.
    let bot = bot_create_blocking(BotCreate {
        name: "无图".to_string(),
        avatar: Some(BotAvatar {
            kind: "emoji".to_string(),
            value: Some("   ".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(bot.avatar.kind, "generated");

    // Unknown enum values are rejected loudly.
    assert!(bot_create_blocking(BotCreate {
        name: "坏运行时".to_string(),
        ..Default::default()
    })
    .is_ok());
    let bad = bot_update_blocking(
        bot.id.clone(),
        BotPatch {
            runtime: Some(BotRuntime {
                kind: "magic".to_string(),
                permission_mode: "ask".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    assert!(bad.is_err());

    // Capability lists are deduped and trimmed.
    let caps = sanitize_capabilities(&BotCapabilities {
        skills: vec![
            " a ".to_string(),
            "a".to_string(),
            "".to_string(),
            "b".to_string(),
        ],
        tools: vec![],
        mcp_servers: vec![],
    });
    assert_eq!(caps.skills, vec!["a".to_string(), "b".to_string()]);

    // Memory limits are clamped to a usable window.
    let clamped = bot_update_blocking(
        bot.id.clone(),
        BotPatch {
            memory: Some(BotMemoryConfig {
                enabled: true,
                write_approval: false,
                memory_char_limit: 1,
                review_enabled: true,
                review_every_n_turns: 0,
            }),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(clamped.memory.memory_char_limit, 200);
    assert_eq!(clamped.memory.review_every_n_turns, 1);
}

#[test]
fn generated_avatar_keeps_the_paper_fields_and_drops_junk() {
    let _home = ScratchHome::new("avatar-fields");
    let bot = bot_create_blocking(BotCreate {
        name: "纸片".to_string(),
        avatar: Some(BotAvatar {
            kind: "generated".to_string(),
            fold_shape: Some("star".to_string()),
            eyes: Some("curious".to_string()),
            hue: Some(321.0),
            saturation: Some(74.0),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(bot.avatar.fold_shape.as_deref(), Some("star"));
    assert_eq!(bot.avatar.eyes.as_deref(), Some("curious"));
    assert_eq!(bot.avatar.hue, Some(321.0));

    // A shape / expression this build does not know is dropped, and the
    // colour is clamped — a stale config degrades, it never fails.
    let patched = bot_update_blocking(
        bot.id.clone(),
        BotPatch {
            avatar: Some(BotAvatar {
                kind: "generated".to_string(),
                fold_shape: Some("hexagon".to_string()),
                eyes: Some("smug".to_string()),
                hue: Some(900.0),
                saturation: Some(-20.0),
                lightness: Some(2.0),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(patched.avatar.fold_shape, None);
    assert_eq!(patched.avatar.eyes, None);
    assert_eq!(patched.avatar.hue, Some(360.0));
    assert_eq!(patched.avatar.saturation, Some(0.0));
    assert_eq!(patched.avatar.lightness, Some(5.0));
}

#[test]
fn legacy_avatar_fields_are_read_but_never_rewritten() {
    let _home = ScratchHome::new("avatar-legacy");
    let root = bots_dir();
    std::fs::create_dir_all(bot_dir(&root, "old")).unwrap();
    std::fs::write(
        bot_dir(&root, "old").join("bot.json"),
        r##"{"id":"old","slug":"old","name":"旧的","avatar":{"type":"generated","shape":"heart","color":"#ff0000","face":"smile"},"source":"custom","schemaVersion":1,"createdAt":1,"updatedAt":1}"##,
    )
    .unwrap();
    let bot = load_bot(&bot_dir(&root, "old")).unwrap().unwrap();
    assert_eq!(bot.avatar.shape.as_deref(), Some("heart"));
    assert_eq!(bot.avatar.color.as_deref(), Some("#ff0000"));

    // Touching anything else rewrites the file without the legacy keys,
    // and the frontend has folded them into the new fields by then.
    let updated = bot_update_blocking(
        "old".to_string(),
        BotPatch {
            avatar: Some(BotAvatar {
                kind: "generated".to_string(),
                fold_shape: Some("heart".to_string()),
                eyes: Some("happy".to_string()),
                hue: Some(0.0),
                saturation: Some(100.0),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(updated.avatar.shape, None);
    let raw = std::fs::read_to_string(bot_dir(&root, "old").join("bot.json")).unwrap();
    assert!(
        !raw.contains("\"shape\""),
        "legacy keys must not be written: {raw}"
    );
    assert!(raw.contains("foldShape"));
}

#[test]
fn corrupt_meta_is_skipped_not_fatal() {
    let _home = ScratchHome::new("corrupt");
    let bot = create("好的");
    let broken = bot_dir(&bots_dir(), "broken");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join("bot.json"), "{not json").unwrap();
    let list = bot_list_blocking().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, bot.id);
}

#[test]
fn pinned_sorts_first() {
    let _home = ScratchHome::new("order");
    let first = create("甲");
    let second = create("乙");
    // Same-millisecond timestamps would make the fallback order (name)
    // decide; pinning is what we are asserting.
    bot_update_blocking(
        second.id.clone(),
        BotPatch {
            pinned: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    let list = bot_list_blocking().unwrap();
    assert_eq!(list[0].id, second.id);
    assert_eq!(list[1].id, first.id);
}

// ---- migration ----

#[test]
fn migration_turns_v1_agents_into_bots_and_keeps_a_backup() {
    let scratch = ScratchDir::new("basic");
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    let source = scratch.path("agents.json");
    fs::write(
        &source,
        r#"{"agents":[
            {"id":"a1","name":"代码审查","prompt":"审查 diff","icon":"🤖","createdAt":1789652018569},
            {"id":"a2","name":"旧图标","icon":"agent-robot-06","createdAt":2},
            {"id":"","name":"无名 id","prompt":null},
            {"id":"a4","name":"   "}
        ]}"#,
    )
    .unwrap();
    let root = scratch.path("bots");

    let created = migrate_agents_from(&db, &source, &root).unwrap();
    assert_eq!(created, 3, "the blank-name entry is skipped");
    let bots = list_bots_in(&root).unwrap();
    assert_eq!(bots.len(), 3);

    let a1 = bots.iter().find(|b| b.id == "a1").unwrap();
    assert_eq!(a1.name, "代码审查");
    assert_eq!(a1.soul, "审查 diff", "the v1 prompt becomes SOUL");
    assert_eq!(a1.instructions, "");
    assert_eq!(a1.created_at, 1789652018569);
    assert_eq!(a1.avatar.kind, "emoji");
    assert_eq!(a1.avatar.value.as_deref(), Some("🤖"));

    // A legacy preset icon id is NOT inlined into the avatar: it becomes
    // a deterministic generated avatar instead.
    let a2 = bots.iter().find(|b| b.id == "a2").unwrap();
    assert_eq!(a2.avatar.kind, "generated");
    assert!(a2.avatar.fold_shape.is_some() && a2.avatar.hue.is_some());
    assert_eq!(
        a2.avatar.color, None,
        "legacy fields are never written back"
    );

    // The original file is retired and a byte-identical backup remains.
    assert!(!source.is_file());
    assert!(scratch.path("agents.json.v1").is_file());
    assert_eq!(
        fs::read_to_string(scratch.path("agents.json.migrated.bak")).unwrap(),
        r#"{"agents":[
            {"id":"a1","name":"代码审查","prompt":"审查 diff","icon":"🤖","createdAt":1789652018569},
            {"id":"a2","name":"旧图标","icon":"agent-robot-06","createdAt":2},
            {"id":"","name":"无名 id","prompt":null},
            {"id":"a4","name":"   "}
        ]}"#
    );
}

#[test]
fn migration_is_idempotent_and_never_resurrects_deleted_bots() {
    let scratch = ScratchDir::new("idempotent");
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    let source = scratch.path("agents.json");
    fs::write(
        &source,
        r#"{"agents":[{"id":"a1","name":"一","prompt":"p1"}]}"#,
    )
    .unwrap();
    let root = scratch.path("bots");
    assert_eq!(migrate_agents_from(&db, &source, &root).unwrap(), 1);

    // Second run: flag is set, nothing happens.
    assert_eq!(migrate_agents_from(&db, &source, &root).unwrap(), 0);
    assert_eq!(list_bots_in(&root).unwrap().len(), 1);

    // Even if the v1 file comes back, a bot the user deleted stays gone.
    fs::remove_dir_all(bot_dir(&root, "a1")).unwrap();
    fs::write(&source, r#"{"agents":[{"id":"a1","name":"一"}]}"#).unwrap();
    let db2 = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    assert_eq!(migrate_agents_from(&db2, &source, &root).unwrap(), 0);
    assert!(list_bots_in(&root).unwrap().is_empty());
}

#[test]
fn migration_without_v1_file_only_sets_the_flag() {
    let scratch = ScratchDir::new("nov1");
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    let root = scratch.path("bots");
    assert_eq!(
        migrate_agents_from(&db, &scratch.path("missing.json"), &root).unwrap(),
        0
    );
    assert!(!root.exists());
    let conn = db.0.lock();
    let flag: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key='agents_to_bots_migration_v1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(flag, "1");
}

#[test]
fn legacy_app_import_merges_and_never_overwrites() {
    let scratch = ScratchDir::new("legacy");
    let db = crate::db::Db::open_at(&scratch.path("app.db")).unwrap();
    let legacy = scratch.path("agent.json");
    fs::write(
        &legacy,
        r#"{
            "selectedAgentId": "a1",
            "agents": {
                "a0": {"id": "a0", "name": "旧名字"},
                "a1": {"id": "a1", "name": "审查", "prompt": "看 diff", "createdAt": 1789652018569, "icon": "agent-robot-06"},
                "a2": {"id": "", "name": "emoji", "icon": "🤖", "createdAt": 2},
                "a3": {"id": "a3", "name": "   "}
            }
        }"#,
    )
    .unwrap();
    let root = scratch.path("bots");
    // A bot already created in the new app keeps its own data.
    let existing = Bot {
        id: "a0".to_string(),
        slug: "existing".to_string(),
        name: "已有".to_string(),
        title: None,
        description: None,
        avatar: BotAvatar::default(),
        soul: "保留".to_string(),
        instructions: String::new(),
        capabilities: BotCapabilities::default(),
        runtime: BotRuntime::default(),
        memory: BotMemoryConfig::default(),
        source: "custom".to_string(),
        builtin_id: None,
        pinned: false,
        hidden: false,
        schema_version: 1,
        created_at: 9,
        updated_at: 9,
    };
    write_bot(&root, &existing).unwrap();

    import_legacy_app_agents_from(&db, &legacy, &root).unwrap();
    let bots = list_bots_in(&root).unwrap();
    assert_eq!(
        bots.len(),
        3,
        "a0 kept, a1/a2 imported, blank-name a3 skipped"
    );

    let a0 = bots.iter().find(|b| b.id == "a0").unwrap();
    assert_eq!(a0.name, "已有", "an existing id is never overwritten");
    assert_eq!(a0.soul, "保留");

    let a1 = bots.iter().find(|b| b.id == "a1").unwrap();
    assert_eq!(a1.soul, "看 diff");
    assert_eq!(a1.created_at, 1789652018569);

    let a2 = bots.iter().find(|b| b.id == "a2").unwrap();
    assert_eq!(a2.avatar.kind, "emoji");
    assert_eq!(a2.avatar.value.as_deref(), Some("🤖"));

    // Flag set: a later deletion is not resurrected. (The delete goes
    // through the filesystem directly: the test drives explicit paths,
    // while bot_delete_blocking resolves the process-global bots dir.)
    fs::remove_dir_all(bot_dir(&root, &a2.id)).unwrap();
    fs::write(&legacy, r#"{"agents": {"a9": {"id": "a9", "name": "九"}}}"#).unwrap();
    import_legacy_app_agents_from(&db, &legacy, &root).unwrap();
    assert_eq!(list_bots_in(&root).unwrap().len(), 2);
}
