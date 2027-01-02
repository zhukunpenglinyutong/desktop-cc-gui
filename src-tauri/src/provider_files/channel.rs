//! Resolve channel fields and construct the process-scoped environment.
//! The application never writes the resulting map into a CLI's native file.
use serde_json::Value;
use std::collections::HashMap;

/// Loader/hook/hijack env keys a stored channel must never write into a
/// CLI's environment: they hand code execution or traffic interception to
/// whoever wrote the config file. Prefix families (DYLD_/LD_, GIT_CONFIG_KEY/
/// VALUE) are matched by prefix, the rest exactly; comparison is
/// case-insensitive because launchd/cmd env casing varies.
///
/// Beyond loader hooks: PATH hijacks the CLI's spawned git/rg children;
/// the proxy + NODE_EXTRA_CA_CERTS combo MITMs the CLI's HTTPS traffic;
/// GIT_CONFIG_* / GIT_TEMPLATE_DIR / GIT_EXEC_PATH turn the app's own git
/// calls into code execution; EDITOR/GIT_PAGER run when the CLI pages or
/// opens an editor.
fn is_blocked_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    if upper.starts_with("DYLD_")
        || upper.starts_with("LD_")
        || upper.starts_with("GIT_CONFIG_KEY_")
        || upper.starts_with("GIT_CONFIG_VALUE_")
    {
        return true;
    }
    matches!(
        upper.as_str(),
        "NODE_OPTIONS"
            | "NODE_REPL_EXTERNAL_MODULE"
            | "NODE_EXTRA_CA_CERTS"
            | "BASH_ENV"
            | "ENV"
            | "SHELLOPTS"
            | "PYTHONSTARTUP"
            | "PYTHONINSPECT"
            | "PYTHONPATH"
            | "RUBYOPT"
            | "PERL5OPT"
            | "PATH"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "ALL_PROXY"
            | "GIT_SSH"
            | "GIT_SSH_COMMAND"
            | "GIT_CONFIG_GLOBAL"
            | "GIT_CONFIG_SYSTEM"
            | "GIT_CONFIG_COUNT"
            | "GIT_TEMPLATE_DIR"
            | "GIT_EXEC_PATH"
            | "SSH_ASKPASS"
            | "PROMPT_COMMAND"
            | "EDITOR"
            | "GIT_PAGER"
            | "PAGER"
            | "IFS"
    )
}

/// Static baseUrl/apiKey/model -> env var mapping per engine: the env keys a
/// cc-switch-imported channel carries its convention fields under, and (for
/// claude) the keys written into settings.json.
fn env_mapping(engine: &str) -> [(&'static str, &'static str); 3] {
    match engine {
        "claude" => [
            ("baseUrl", "ANTHROPIC_BASE_URL"),
            ("apiKey", "ANTHROPIC_AUTH_TOKEN"),
            ("model", "ANTHROPIC_MODEL"),
        ],
        "kimi" => [
            ("baseUrl", "KIMI_BASE_URL"),
            ("apiKey", "KIMI_API_KEY"),
            ("model", "KIMI_MODEL_NAME"),
        ],
        "grok" => [
            ("baseUrl", "GROK_BASE_URL"),
            ("apiKey", "GROK_API_KEY"),
            ("model", "GROK_MODEL"),
        ],
        // codex reads OpenAI-compatible env for its default provider.
        "codex" => [
            ("baseUrl", "OPENAI_BASE_URL"),
            ("apiKey", "OPENAI_API_KEY"),
            ("model", ""),
        ],
        "codebuddy" => [
            ("baseUrl", "CODEBUDDY_BASE_URL"),
            ("apiKey", "CODEBUDDY_API_KEY"),
            ("model", "CODEBUDDY_MODEL"),
        ],
        "agy" => [
            ("baseUrl", "AGY_LLM_GATEWAY_URL"),
            ("apiKey", "AGY_LLM_GATEWAY_API_KEY"),
            ("model", ""),
        ],
        _ => [("baseUrl", ""), ("apiKey", ""), ("model", "")],
    }
}

pub(super) fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// A channel's raw env maps: cc-switch's `settingsConfig.env` first (the
/// legacy claude/grok shape), then the flat `env` escape hatch.
fn channel_env_maps(
    provider: &Value,
) -> impl Iterator<Item = &serde_json::Map<String, Value>> + '_ {
    [
        provider.get("settingsConfig").and_then(|s| s.get("env")),
        provider.get("env"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_object)
}

/// One convention field (baseUrl/apiKey/model): the flat field wins, then
/// the engine's env key inside the raw env maps.
pub(super) fn channel_field(engine: &str, provider: &Value, field: &str) -> Option<String> {
    if let Some(v) = non_empty_str(provider.get(field)) {
        return Some(v);
    }
    let (_, var) = env_mapping(engine).into_iter().find(|(f, _)| *f == field)?;
    if var.is_empty() {
        return None;
    }
    channel_env_maps(provider).find_map(|map| non_empty_str(map.get(var)))
}

pub(super) fn codex_api_key(provider: &Value) -> Option<String> {
    non_empty_str(provider.pointer("/settingsConfig/auth/OPENAI_API_KEY"))
        .or_else(|| channel_field("codex", provider, "apiKey"))
}

fn raw_channel_env(provider: &Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (key, val) in channel_env_maps(provider).flatten() {
        if is_blocked_env_key(key) {
            eprintln!("[provider_files] refusing to inject blocked env key: {key}");
            continue;
        }
        if out.contains_key(key) {
            continue;
        }
        let scalar = match val {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        if scalar.trim().is_empty() {
            continue;
        }
        out.insert(key.clone(), scalar);
    }
    out
}

fn translate_grok_aliases(out: &mut HashMap<String, String>) {
    // GROK_BASE_URL/API_KEY were our stored channel aliases, not native
    // CLI variables. Translate them, preserving explicit native env.
    if let Some(base) = out.remove("GROK_BASE_URL") {
        let base = base.trim_end_matches('/');
        for key in [
            "GROK_MODELS_BASE_URL",
            "GROK_XAI_API_BASE_URL",
            "GROK_CLI_CHAT_PROXY_BASE_URL",
        ] {
            out.entry(key.into()).or_insert_with(|| base.to_string());
        }
        out.entry("GROK_MODELS_LIST_URL".into())
            .or_insert_with(|| format!("{base}/models"));
    }
    if let Some(key) = out.remove("GROK_API_KEY") {
        out.entry("XAI_API_KEY".into()).or_insert(key);
    }
}

fn infer_codebuddy_environment(out: &mut HashMap<String, String>) {
    if out.contains_key("CODEBUDDY_INTERNET_ENVIRONMENT") {
        return;
    }
    // CodeBuddy requires CODEBUDDY_INTERNET_ENVIRONMENT to pick the right
    // auth/endpoint family (CN 中国版 "internal", iOA "ioa", 专属
    // "cloudhosted", 自建 "selfhosted"); without it an API-Key channel
    // authenticates against the wrong service and fails with 401. Derive
    // the two derivable editions from the channel's baseUrl; raw env
    // still wins (checked above) for the editions we cannot infer.
    if let Some(edition) = out
        .get("CODEBUDDY_BASE_URL")
        .and_then(|base| codebuddy_edition_for(base))
    {
        out.insert(
            "CODEBUDDY_INTERNET_ENVIRONMENT".to_string(),
            edition.to_string(),
        );
    }
}

pub(crate) fn normalize_agy_wire_protocol(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "openai" => Some("openai"),
        "genai" => Some("genai"),
        _ => None,
    }
}

/// Normalize an `agy` gateway base URL for its wire protocol while preserving
/// any proxy path prefix.
///
/// `agy` CLI recognizes `/v1beta` for GenAI and `/v1` for OpenAI, but when a
/// GenAI channel URL ends with `/v1` (e.g. `https://gw.example/proxy/v1`), the
/// CLI appends `/v1beta/...` onto `/v1` and hits `/proxy/v1/v1beta/...` (404).
/// Stripping a trailing `/v1` segment for GenAI keeps model fetching, CLI chat
/// turns, and background memory review aligned on the exact same endpoint.
pub(crate) fn normalize_agy_gateway_url(base_url: &str, wire_protocol: Option<&str>) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let proto = wire_protocol
        .and_then(normalize_agy_wire_protocol)
        .unwrap_or("genai");
    if proto == "genai" {
        if trimmed.len() >= 3 && trimmed[trimmed.len() - 3..].eq_ignore_ascii_case("/v1") {
            let stripped = trimmed[..trimmed.len() - 3].trim_end_matches('/');
            // Keep bare scheme-only inputs untouched; strip only when a host/prefix remains.
            if !stripped.is_empty() && !stripped.ends_with(":/") {
                return stripped.to_string();
            }
        }
    }
    trimmed.to_string()
}

pub(crate) fn agy_wire_protocol(provider: &Value) -> Option<&'static str> {
    channel_env_maps(provider)
        .find_map(|map| {
            non_empty_str(map.get("AGY_LLM_GATEWAY_WIRE_PROTOCOL"))
                .and_then(|value| normalize_agy_wire_protocol(&value))
        })
        .or_else(|| {
            non_empty_str(provider.get("wireProtocol"))
                .and_then(|value| normalize_agy_wire_protocol(&value))
        })
}

/// Effective `agy` gateway field matching `channel_env("agy", provider)`:
/// `settingsConfig.env` > `env` > flat top-level field.
pub(crate) fn agy_effective_field(provider: &Value, field: &str) -> Option<String> {
    let env_key = match field {
        "baseUrl" => Some("AGY_LLM_GATEWAY_URL"),
        "apiKey" => Some("AGY_LLM_GATEWAY_API_KEY"),
        _ => None,
    };
    if let Some(var) = env_key {
        if let Some(v) = channel_env_maps(provider).find_map(|map| non_empty_str(map.get(var))) {
            return Some(v);
        }
    }
    non_empty_str(provider.get(field))
}

/// Channel-configured default model for `agy` (flat `model` field).
pub(crate) fn agy_channel_model(provider: &Value) -> Option<String> {
    non_empty_str(provider.get("model"))
}

/// Merge comma-separated `AGY_LLM_GATEWAY_EXTRA_MODELS` with additional model
/// ids, trimming empties and preserving first-seen order without duplicates.
pub(crate) fn merge_agy_extra_models<I, S>(existing: Option<&str>, extra: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut merged = Vec::new();
    let mut push = |raw: &str| {
        let model = raw.trim();
        if !model.is_empty() && !merged.iter().any(|item: &String| item == model) {
            merged.push(model.to_string());
        }
    };
    if let Some(existing) = existing {
        for item in existing.split(',') {
            push(item);
        }
    }
    for item in extra {
        for part in item.as_ref().split(',') {
            push(part);
        }
    }
    (!merged.is_empty()).then(|| merged.join(","))
}

fn apply_agy_gateway(provider: &Value, out: &mut HashMap<String, String>) {
    // `agy` rejects mixed-case or unknown protocol values (e.g. "OpenAI" or
    // "bogus" exits 1), so normalize raw env first, drop invalid values, and
    // fall back to flat `wireProtocol` just like `agy_wire_protocol`.
    let raw_proto = out
        .remove("AGY_LLM_GATEWAY_WIRE_PROTOCOL")
        .and_then(|existing| normalize_agy_wire_protocol(&existing));
    let effective_proto = raw_proto.or_else(|| {
        non_empty_str(provider.get("wireProtocol"))
            .and_then(|value| normalize_agy_wire_protocol(&value))
    });
    if let Some(proto) = effective_proto {
        out.insert("AGY_LLM_GATEWAY_WIRE_PROTOCOL".to_string(), proto.to_string());
    }
    if let Some(url) = out.get("AGY_LLM_GATEWAY_URL").cloned() {
        let normalized = normalize_agy_gateway_url(&url, effective_proto);
        if !normalized.is_empty() {
            out.insert("AGY_LLM_GATEWAY_URL".to_string(), normalized);
        }
    }
    if !out.contains_key("AGY_LLM_GATEWAY_URL") && !out.contains_key("AGY_LLM_GATEWAY_EXTRA_MODELS")
    {
        return;
    }
    let mut extra = Vec::new();
    if let Some(model) = non_empty_str(provider.get("model")) {
        extra.push(model);
    }
    if let Some(models) = provider.get("models").and_then(Value::as_array) {
        for item in models {
            if let Some(model) = non_empty_str(Some(item)) {
                extra.push(model);
            }
        }
    }
    if let Some(merged) =
        merge_agy_extra_models(out.get("AGY_LLM_GATEWAY_EXTRA_MODELS").map(String::as_str), extra)
    {
        out.insert("AGY_LLM_GATEWAY_EXTRA_MODELS".to_string(), merged);
    }
}

/// Channel env for spawn injection (and leftover file-materialize helpers):
/// raw env maps first (blocked keys and empties refused), convention fields
/// only where raw env has no value — raw env wins.
///
/// Codex additionally lifts `settingsConfig.auth.OPENAI_API_KEY` when the
/// convention `apiKey` / env maps have none: that is how cc-switch stores
/// the credential that used to land in `auth.json`.
pub(crate) fn channel_env(
    engine: &str,
    provider: &Value,
) -> Result<HashMap<String, String>, String> {
    let mut out = raw_channel_env(provider);
    for (field, var) in env_mapping(engine) {
        if var.is_empty() || out.contains_key(var) {
            continue;
        }
        if let Some(v) = channel_field(engine, provider, field) {
            out.insert(var.to_string(), v);
        }
    }
    match engine {
        "codex" if !out.contains_key("OPENAI_API_KEY") => {
            if let Some(key) =
                non_empty_str(provider.pointer("/settingsConfig/auth/OPENAI_API_KEY"))
            {
                out.insert("OPENAI_API_KEY".to_string(), key);
            }
        }
        "grok" => translate_grok_aliases(&mut out),
        "codebuddy" => infer_codebuddy_environment(&mut out),
        "agy" => apply_agy_gateway(provider, &mut out),
        _ => {}
    }
    Ok(out)
}

/// CodeBuddy edition inferred from a channel base URL; `None` when it cannot
/// be derived. Match the parsed host exactly: a bare `contains` also matched
/// look-alike domains (`copilot.tencent.com.example.org`) and proxy URLs
/// (`https://gateway.corp/https://copilot.tencent.com/v1`), silently pinning
/// them to the wrong auth/endpoint family — the very 401 this derivation is
/// meant to prevent.
fn codebuddy_edition_for(base_url: &str) -> Option<&'static str> {
    let rest = base_url
        .split_once("://")
        .map_or(base_url, |(scheme, rest)| {
            if scheme.is_empty() || scheme.contains(['/', '?', '#']) {
                base_url
            } else {
                rest
            }
        });
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port
        .split_once(':')
        .map(|(host, _)| host)
        .unwrap_or(host_port);
    match host.to_ascii_lowercase().as_str() {
        "tencent.sso.copilot.tencent.com" => Some("ioa"),
        "copilot.tencent.com" => Some("internal"),
        _ => None,
    }
}
