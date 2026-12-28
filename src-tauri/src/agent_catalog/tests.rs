use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

// HOME is process-global and paths::home_dir reads it under cfg(test);
// serialize through the crate-wide lock shared with every such test.

struct ScratchHome {
    dir: PathBuf,
    previous: Option<std::ffi::OsString>,
    _guard: parking_lot::MutexGuard<'static, ()>,
}

impl ScratchHome {
    fn new(name: &str) -> Self {
        let guard = crate::paths::HOME_ENV_LOCK.lock();
        let dir =
            std::env::temp_dir().join(format!("ccgui-agent-catalog-{name}-{}", std::process::id()));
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

fn prompt_fixture(prompt: &str, expected_hash: &str) -> (LoadedCatalog, PathBuf) {
    let bundled = load_catalog_from_root(default_catalog_root()).expect("catalog");
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "ccgui-agent-catalog-{}-{}",
        std::process::id(),
        suffix
    ));
    fs::create_dir_all(&root).expect("fixture dir");
    fs::write(root.join("prompt.md"), prompt).expect("fixture prompt");
    let mut agent = bundled.agents[0].clone();
    agent.prompt_path = "prompt.md".to_string();
    agent.prompt_hash = expected_hash.to_string();
    (
        LoadedCatalog {
            root: root.clone(),
            manifest: bundled.manifest,
            agents: vec![agent],
        },
        root,
    )
}

#[test]
fn normalizes_enabled_ids_deterministically() {
    let ids = vec![
        " agency-agents:engineering/engineering-ai-engineer ".to_string(),
        "invalid".to_string(),
        "agency-agents:engineering/engineering-ai-engineer".to_string(),
        "agency-agents:design/design-ui-designer".to_string(),
    ];
    assert_eq!(
        normalized_enabled_builtin_agent_ids(&ids),
        vec![
            "agency-agents:design/design-ui-designer".to_string(),
            "agency-agents:engineering/engineering-ai-engineer".to_string(),
        ]
    );
}

#[test]
fn bundled_catalog_loads_from_dev_root_with_expected_counts() {
    // Dev-mode resolution: no bundle resource dir, so the walk must land
    // on CARGO_MANIFEST_DIR/resources/agent-catalogs/agency-agents.
    let catalog = load_catalog(None).expect("catalog");
    assert_eq!(catalog.root, default_catalog_root());
    assert_eq!(catalog.manifest.divisions.len(), 17);
    assert_eq!(catalog.agents.len(), 248);
    assert!(catalog.agents.iter().all(|agent| {
        !agent.name.zh_cn.trim().is_empty() && !agent.description.zh_cn.trim().is_empty()
    }));
}

#[test]
fn rejects_tampered_catalog_source_identity() {
    let bundled_root = default_catalog_root();
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "ccgui-agent-catalog-identity-{}-{}",
        std::process::id(),
        suffix
    ));
    fs::create_dir_all(&root).expect("fixture dir");
    let mut manifest: serde_json::Value =
        read_json(&bundled_root.join("manifest.json"), "fixture manifest").expect("manifest");
    manifest["sourceUrl"] = serde_json::Value::String("javascript:alert(1)".to_string());
    fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");
    fs::copy(bundled_root.join("agents.json"), root.join("agents.json")).expect("copy agents");

    assert!(load_catalog_from_root(root.clone())
        .expect_err("tampered source identity must fail")
        .contains("identity"));
    fs::remove_dir_all(root).expect("remove identity fixture");
}

#[test]
fn prompt_resolution_checks_hash() {
    // Every bundled prompt must match its pinned hash — a single drifted
    // file (e.g. CRLF checkout on Windows) breaks only that agent at
    // runtime, so sampling agents[0] is not enough.
    let catalog = load_catalog_from_root(default_catalog_root()).expect("catalog");
    for agent in &catalog.agents {
        let (resolved, prompt) = resolve_prompt(&catalog, &agent.id)
            .unwrap_or_else(|error| panic!("prompt `{}` must resolve: {error}", agent.id));
        assert!(!prompt.trim().is_empty());
        assert_eq!(resolved.prompt_hash.len(), 64);
    }
}

#[test]
fn rejects_unsafe_ids_and_invalid_prompt_bodies() {
    assert!(validate_agent_id("agency-agents:../secret").is_err());
    assert!(validate_safe_relative_path("/absolute/prompt.md", "prompt").is_err());

    let (empty_catalog, empty_root) = prompt_fixture("", &format!("{:x}", Sha256::digest([])));
    let empty_id = empty_catalog.agents[0].id.clone();
    assert!(resolve_prompt(&empty_catalog, &empty_id)
        .expect_err("empty prompt must fail")
        .contains("empty"));
    fs::remove_dir_all(empty_root).expect("remove empty fixture");

    let (mismatch_catalog, mismatch_root) = prompt_fixture("prompt", &"0".repeat(64));
    let mismatch_id = mismatch_catalog.agents[0].id.clone();
    assert!(resolve_prompt(&mismatch_catalog, &mismatch_id)
        .expect_err("hash mismatch must fail")
        .contains("hash mismatch"));
    fs::remove_dir_all(mismatch_root).expect("remove mismatch fixture");
}

#[test]
fn chinese_locale_resolves_for_both_chinese_variants() {
    let value = LocalizedText {
        en: "Engineering".to_string(),
        zh_cn: "工程研发".to_string(),
    };
    assert_eq!(localized_text(&value, "zh"), "工程研发");
    assert_eq!(localized_text(&value, "zh-CN"), "工程研发");
    assert_eq!(localized_text(&value, "zh-TW"), "工程研发");
    assert_eq!(localized_text(&value, "ja"), "Engineering");
    assert_eq!(localized_text(&value, "en"), "Engineering");
}

#[test]
fn catalog_view_marks_enabled_and_counts_per_division() {
    let catalog = load_catalog_from_root(default_catalog_root()).expect("catalog");
    let agent = catalog.agents[0].clone();
    let enabled = vec![agent.id.clone()];
    let view = build_catalog_view(&catalog, "zh", &enabled);
    assert_eq!(view.provider.id, PROVIDER_ID);
    assert_eq!(view.provider.license, "MIT");
    assert_eq!(view.divisions.len(), 17);
    assert_eq!(view.agents.len(), 248);
    let enabled_view = view
        .agents
        .iter()
        .find(|a| a.id == agent.id)
        .expect("agent view");
    assert!(enabled_view.enabled);
    assert_eq!(enabled_view.name, agent.name.zh_cn);
    let division = view
        .divisions
        .iter()
        .find(|d| d.id == agent.division_id)
        .expect("division view");
    assert_eq!(division.enabled_count, 1);
    assert_eq!(
        division.label,
        catalog
            .manifest
            .divisions
            .iter()
            .find(|d| d.id == agent.division_id)
            .expect("division")
            .label
            .zh_cn
    );
}

#[test]
fn apply_helpers_flip_agents_and_divisions() {
    let catalog = load_catalog_from_root(default_catalog_root()).expect("catalog");
    let division_id = catalog.agents[0].division_id.clone();
    let division_agent_ids: HashSet<&str> = catalog
        .agents
        .iter()
        .filter(|agent| agent.division_id == division_id)
        .map(|agent| agent.id.as_str())
        .collect();
    let division_size = division_agent_ids.len();
    assert!(
        division_size > 1,
        "fixture division should hold several agents"
    );

    // Enabling a division enables exactly its agents; disabling one agent
    // inside it leaves the rest; disabling the division clears them all
    // but preserves an unrelated id.
    let all = apply_division_enabled(&[], &division_agent_ids, true);
    assert_eq!(all.len(), division_size);
    let one_off = apply_agent_enabled(&all, &catalog.agents[0].id, false);
    assert_eq!(one_off.len(), division_size - 1);
    let other = "agency-agents:design/design-ui-designer".to_string();
    let with_other = apply_agent_enabled(&all, &other, true);
    let cleared = apply_division_enabled(&with_other, &division_agent_ids, false);
    assert_eq!(cleared, vec![other]);
}

#[test]
fn enabled_ids_round_trip_through_settings_json() {
    let _home = ScratchHome::new("settings-round-trip");
    crate::paths::ensure_dirs().unwrap();

    // Default (missing key) reads back as an empty list.
    let settings = crate::settings::read_settings().expect("default settings");
    assert!(settings.enabled_builtin_agent_ids.is_empty());

    // Persist a toggled set through the same write path the commands use.
    let ids = apply_agent_enabled(
        &[],
        "agency-agents:engineering/engineering-ai-engineer",
        true,
    );
    let warning = {
        let _guard = crate::settings::settings_write_lock();
        let mut settings = crate::settings::read_settings().expect("settings");
        settings.enabled_builtin_agent_ids = ids.clone();
        crate::settings::persist_settings_committed(&mut settings).expect("persist")
    };
    assert!(warning.is_none());

    let reloaded = crate::settings::read_settings().expect("reloaded settings");
    assert_eq!(
        reloaded.enabled_builtin_agent_ids,
        vec!["agency-agents:engineering/engineering-ai-engineer".to_string()]
    );
    // The settings.json key stays camelCase like every other field.
    let raw = fs::read_to_string(crate::paths::settings_path()).expect("settings.json");
    assert!(raw.contains("\"enabledBuiltinAgentIds\""));

    // Disabling removes it again.
    let cleared = apply_agent_enabled(
        &reloaded.enabled_builtin_agent_ids,
        "agency-agents:engineering/engineering-ai-engineer",
        false,
    );
    assert!(cleared.is_empty());
}
