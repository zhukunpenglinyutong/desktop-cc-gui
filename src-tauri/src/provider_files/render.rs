//! Recreate the old managed configuration in memory for migration checks.
//! Grok also consumes its renderer when preparing a per-send config.
use super::channel::{channel_env, channel_field, codex_api_key, non_empty_str};
use serde_json::Value;
use toml_edit::{value, DocumentMut, Item, Table};

// ── claude: settings.json ───────────────────────────────────────────────────

pub(super) fn render_claude(base: &str, provider: &Value) -> Result<String, String> {
    let mut doc: Value =
        serde_json::from_str(base).map_err(|_| "Invalid legacy Claude settings JSON")?;
    if !doc.is_object() {
        return Err("Legacy Claude settings root is not a JSON object".into());
    }
    // Provider-selection keys in the base are residue from whatever managed
    // the file before cc-gui (another provider switcher captured in the
    // snapshot). A channel owns them outright: strip them so a polluted
    // snapshot can't resurrect foreign endpoints/credentials/model mappings
    // on every apply. The 官方配置 restore path is untouched — it still
    // returns the snapshot byte-for-byte.
    if let Some(env) = doc.get_mut("env").and_then(Value::as_object_mut) {
        for key in CLAUDE_MANAGED_ENV_KEYS {
            env.remove(key);
        }
        if env.is_empty() {
            doc.as_object_mut().unwrap().remove("env");
        }
    }
    // cc-switch channels carry a full settingsConfig: merge its top-level
    // keys (env deep-merged below), keeping the user's unrelated settings.
    if let Some(sc) = provider.get("settingsConfig").and_then(Value::as_object) {
        for (key, val) in sc {
            if key != "env" {
                doc[key] = val.clone();
            }
        }
    }
    let env = channel_env("claude", provider)?;
    if !env.is_empty() {
        if !doc.get("env").is_some_and(Value::is_object) {
            doc["env"] = Value::Object(serde_json::Map::new());
        }
        for (key, val) in env {
            doc["env"][key] = Value::String(val);
        }
    }
    serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())
}

/// Provider-selection env keys a claude channel owns outright once cc-gui
/// manages settings.json: endpoint, credentials, and model routing. The three
/// convention keys mirror env_mapping("claude"); ANTHROPIC_API_KEY is the
/// alternate credential key the dialog recognizes.
const CLAUDE_MANAGED_ENV_KEYS: [&str; 9] = [
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
];

// ── codex: config.toml + auth.json ──────────────────────────────────────────

/// Top-level scalars a cc-switch codex config manages. Everything else in
/// the user's config.toml (notify hooks, project trust, mcp_servers, …)
/// stays untouched.
const CODEX_MANAGED_SCALARS: [&str; 4] = [
    "model",
    "model_provider",
    "model_reasoning_effort",
    "preferred_auth_method",
];

pub(super) fn render_codex_auth(base: &str, provider: &Value) -> Result<String, String> {
    if let Some(key) = codex_api_key(provider) {
        let mut doc: Value =
            serde_json::from_str(base).map_err(|_| "Invalid legacy Codex auth JSON")?;
        if !doc.is_object() {
            return Err("Legacy Codex auth root is not a JSON object".into());
        }
        doc["OPENAI_API_KEY"] = Value::String(key);
        return serde_json::to_string_pretty(&doc).map_err(|e| e.to_string());
    }
    Ok(base.to_string())
}

pub(super) fn render_codex(base: &str, provider: &Value) -> Result<String, String> {
    let mut doc = base
        .parse::<DocumentMut>()
        .map_err(|_| "Invalid legacy Codex config TOML")?;
    if let Some(text) = provider
        .get("settingsConfig")
        .and_then(|s| s.get("config"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        // cc-switch channel: copy the keys it manages out of its verbatim
        // config.toml into the user's file.
        let src = text
            .parse::<DocumentMut>()
            .map_err(|e| format!("parse channel config.toml: {e}"))?;
        for key in CODEX_MANAGED_SCALARS {
            if let Some(item) = src.get(key) {
                doc[key] = item.clone();
            }
        }
        if let Some(providers) = src.get("model_providers") {
            doc["model_providers"] = providers.clone();
        }
    } else {
        if let Some(base_url) = channel_field("codex", provider, "baseUrl") {
            let name = non_empty_str(provider.get("name")).unwrap_or_else(|| "CC GUI".into());
            let mut table = existing_table(&doc, &["model_providers", "ccgui"])
                .unwrap_or_else(|| Item::Table(Table::new()));
            upsert_str(&mut table, "name", &name);
            upsert_str(&mut table, "base_url", &base_url);
            upsert_str(&mut table, "env_key", "OPENAI_API_KEY");
            upsert_table(&mut doc, &["model_providers", "ccgui"], table);
            doc["model_provider"] = value("ccgui");
        }
        if let Some(model) = channel_field("codex", provider, "model") {
            doc["model"] = value(model);
        }
    }
    Ok(doc.to_string())
}

// ── kimi: config.toml ───────────────────────────────────────────────────────

pub(super) fn render_kimi(base: &str, provider: &Value) -> Result<String, String> {
    let mut doc = base
        .parse::<DocumentMut>()
        .map_err(|_| "Invalid legacy Kimi config TOML")?;
    let base_url = channel_field("kimi", provider, "baseUrl");
    let api_key = channel_field("kimi", provider, "apiKey");
    let model = channel_field("kimi", provider, "model");
    let mut wrote_provider = false;
    if base_url.is_some() || api_key.is_some() {
        let mut table = existing_table(&doc, &["providers", "ccgui"])
            .unwrap_or_else(|| Item::Table(Table::new()));
        // kimi-cli defaults a missing type to "openai"; state it anyway.
        upsert_str(&mut table, "type", "openai");
        if let Some(v) = &base_url {
            upsert_str(&mut table, "base_url", v);
        }
        if let Some(v) = &api_key {
            upsert_str(&mut table, "api_key", v);
        }
        upsert_table(&mut doc, &["providers", "ccgui"], table);
        wrote_provider = true;
    }
    if let Some(model) = model {
        if wrote_provider {
            // Alias into our provider so base_url/api_key actually apply.
            let mut table = existing_table(&doc, &["models", "ccgui"])
                .unwrap_or_else(|| Item::Table(Table::new()));
            upsert_str(&mut table, "provider", "ccgui");
            upsert_str(&mut table, "model", &model);
            upsert_table(&mut doc, &["models", "ccgui"], table);
            doc["default_model"] = value("ccgui");
        } else {
            // No connection details: assume the user named an existing alias.
            doc["default_model"] = value(model);
        }
    }
    Ok(doc.to_string())
}

// ── grok: config.toml ───────────────────────────────────────────────────────

pub(crate) fn render_grok(base: &str, provider: &Value) -> Result<String, String> {
    let mut doc = base
        .parse::<DocumentMut>()
        .map_err(|_| "Invalid legacy Grok config TOML")?;
    for key in ["endpoints", "models", "model"] {
        if doc
            .get(key)
            .is_some_and(|item| item.as_table_like().is_none())
        {
            return Err(format!("Grok config {key} must be a table"));
        }
    }
    if let Some(base_url) = channel_field("grok", provider, "baseUrl") {
        let base_url = base_url.trim_end_matches('/').to_string();
        for key in [
            "models_base_url",
            "xai_api_base_url",
            "cli_chat_proxy_base_url",
        ] {
            doc["endpoints"][key] = value(base_url.clone());
        }
        doc["endpoints"]["models_list_url"] = value(format!("{base_url}/models"));
    }
    let api_key = channel_field("grok", provider, "apiKey");
    if let Some(model) = channel_field("grok", provider, "model") {
        doc["models"]["default"] = value(model.clone());
        let mut table = existing_table(&doc, &["model", model.as_str()])
            .unwrap_or_else(|| Item::Table(Table::new()));
        upsert_str(&mut table, "model", &model);
        // Grok keeps credentials per model table — the only place the CLI
        // reads an api_key from config.
        if let Some(key) = api_key {
            upsert_str(&mut table, "api_key", &key);
        }
        upsert_table(&mut doc, &["model", model.as_str()], table);
    }
    Ok(doc.to_string())
}

// ── toml_edit helpers ───────────────────────────────────────────────────────

/// Read-side indexing panics on a missing key; walk with `get` instead. The
/// returned table is a detached copy: mutate, then write back under the same
/// key (toml_edit's `as_table_like_mut` borrows would not outlive the later
/// document writes).
fn existing_table(doc: &DocumentMut, path: &[&str]) -> Option<Item> {
    let mut item = doc.as_item();
    for key in path {
        item = item.get(*key)?;
    }
    item.as_table_like().map(clone_table_like)
}

/// Insert `table` at `path`, creating missing parents as implicit tables so
/// only the leaf header renders. IndexMut assignment (`doc["a"]["b"] =
/// Item::Table(..)`) silently drops the child under an auto-created parent —
/// walk with or_insert + TableLike::insert instead.
fn upsert_table(doc: &mut DocumentMut, path: &[&str], table: Item) {
    let mut current = doc.as_item_mut();
    for key in &path[..path.len() - 1] {
        if current.get(*key).is_none() {
            // Indexing a missing key yields an Item::None sentinel that
            // silently swallows inserts; assignment is what materializes it.
            let mut t = Table::new();
            t.set_implicit(true);
            current[*key] = Item::Table(t);
        }
        current = &mut current[*key];
    }
    if let Some(parent) = current.as_table_like_mut() {
        parent.insert(path[path.len() - 1], table);
    }
}

fn clone_table_like(table: &dyn toml_edit::TableLike) -> Item {
    let mut copy = Table::new();
    for (key, item) in table.iter() {
        copy[key] = item.clone();
    }
    Item::Table(copy)
}

fn upsert_str(table: &mut Item, key: &str, val: &str) {
    if let Some(t) = table.as_table_like_mut() {
        t.insert(key, value(val));
    }
}
