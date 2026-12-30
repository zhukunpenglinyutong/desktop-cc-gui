use super::EngineModel;

/// Top-level `key = "…"` only: stop at the first `[table]` header so a
/// same-named key inside a table never leaks in. Handles both TOML string
/// quote styles and trailing comments; a full TOML parse is overkill for
/// one scalar.
pub(super) fn parse_top_level_toml_string(content: &str, key: &str) -> Option<String> {
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            break;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name.trim() != key {
            continue;
        }
        if let Some(value) = quoted_string(value.trim_start()) {
            return Some(value.to_string());
        }
    }
    None
}

fn quoted_string(value: &str) -> Option<&str> {
    let quote = value.chars().next()?;
    if !matches!(quote, '"' | '\'') {
        return None;
    }
    let rest = value.strip_prefix(quote)?;
    let model = rest.split_once(quote)?.0.trim();
    (!model.is_empty()).then_some(model)
}

/// Single-entry catalog from one top-level TOML string key in
/// `<home>/config.toml` (codex `model`, kimi `default_model`).
pub(in crate::engine) fn config_toml_model(
    home: &std::path::Path,
    key: &str,
    provider: &str,
) -> Option<EngineModel> {
    let content = std::fs::read_to_string(home.join("config.toml")).ok()?;
    let id = parse_top_level_toml_string(&content, key)?;
    Some(EngineModel {
        id,
        name: None,
        description: None,
        provider: provider.to_string(),
        context_window: None,
    })
}

/// Which entry keys feed each EngineModel field — the alias-table skeleton
/// is shared by grok and kimi, only these key names differ.
pub(in crate::engine) struct AliasFields {
    /// First string-valued key wins; a label equal to the alias is dropped.
    pub name_keys: &'static [&'static str],
    pub context_keys: &'static [&'static str],
    /// Per-entry provider override; absent → the engine default.
    pub provider_key: Option<&'static str>,
}

/// `[<table>."<alias>"]` TOML tables → catalog entries, sorted by alias.
/// Callers extract the default first (their key shapes differ) and promote
/// it with `promote_default`.
pub(in crate::engine) fn alias_table_catalog(
    root: &toml::Value,
    table: &str,
    default_provider: &str,
    fields: &AliasFields,
) -> Vec<EngineModel> {
    let mut models: Vec<EngineModel> = root
        .get(table)
        .and_then(toml::Value::as_table)
        .map(|table| {
            table
                .iter()
                .map(|(alias, entry)| {
                    let name = fields
                        .name_keys
                        .iter()
                        .find_map(|key| entry.get(key).and_then(toml::Value::as_str))
                        .map(str::trim)
                        .filter(|n| !n.is_empty() && *n != alias.as_str())
                        .map(str::to_string);
                    let provider = fields
                        .provider_key
                        .and_then(|key| entry.get(key).and_then(toml::Value::as_str))
                        .unwrap_or(default_provider)
                        .to_string();
                    let context_window = fields
                        .context_keys
                        .iter()
                        .find_map(|key| entry.get(key).and_then(toml::Value::as_integer))
                        .and_then(|n| u64::try_from(n).ok());
                    EngineModel {
                        id: alias.clone(),
                        name,
                        description: None,
                        provider,
                        context_window,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models
}
