//! OpenCode engine — managed-server variant.
//!
//! The built-in `question` tool parks server-side and is answered over HTTP,
//! so a one-shot `opencode run` (nobody to ask) was migrated to the managed
//! `opencode serve` ([`super::opencode_server`]): the turn runs as a server
//! session (create/resume → prompt_async → SSE events), projected in
//! [`super::opencode_session::run_server_turn`]. Verified live: `run --attach
//! --format json` prints NO transcript, so parsing a run child was never an
//! option — the server event stream is the only complete channel.

use super::{BuiltCommand, Engine, EngineEvent, SendRequest};

pub struct OpenCodeEngine;

/// The SSE and SQLite/tree schemas both use JSON numbers. Accept integral
/// floats, but never turn a malformed bucket into evidence of a measured zero.
pub(crate) fn normalize_usage(tokens: &serde_json::Value) -> serde_json::Value {
    use serde_json::{Map, Value};

    const MAX_SAFE: u64 = (1_u64 << 53) - 1;
    fn count(value: &Value) -> Option<u64> {
        let n = value.as_f64()?;
        (n.fract() == 0.0 && (0.0..=MAX_SAFE as f64).contains(&n)).then_some(n as u64)
    }

    let mut usage = Map::new();
    let mut sum = 0;
    for (name, raw) in [
        ("input_tokens", &tokens["input"]),
        ("output_tokens", &tokens["output"]),
        ("reasoning_tokens", &tokens["reasoning"]),
        ("cache_read_input_tokens", &tokens["cache"]["read"]),
        ("cache_creation_input_tokens", &tokens["cache"]["write"]),
    ] {
        if let Some(n) = count(raw).or_else(|| count(&tokens[name])) {
            usage.insert(name.into(), Value::from(n));
            sum += n;
        }
    }
    // The provider's total can already include reasoning in output. Sum the
    // five buckets only as a fallback, and keep the result safe for JS.
    let total = count(&tokens["total"])
        .or_else(|| count(&tokens["total_tokens"]))
        .or_else(|| (!usage.is_empty() && sum <= MAX_SAFE).then_some(sum));
    if let Some(total) = total {
        usage.insert("total_tokens".into(), Value::from(total));
    }
    if let Some(window) = count(&tokens["model_context_window"]) {
        usage.insert("model_context_window".into(), Value::from(window));
    }
    Value::Object(usage)
}

impl Engine for OpenCodeEngine {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn drives_own_transport(&self) -> bool {
        true
    }

    /// Never invoked on the virtual path (`send_host_stream` branches before
    /// the process spawn); a stub keeps the trait contract honest.
    fn build_command(&self, _req: &SendRequest, _bin: &str) -> Result<BuiltCommand, String> {
        Err("opencode runs as a server session; no child process to build".to_string())
    }

    /// Never invoked on the virtual path: frames arrive over the server SSE
    /// and are projected to engine events in opencode_session.
    fn parse_line(&self, _line: &str, _out: &mut Vec<EngineEvent>) {}

    fn supports_images(&self) -> bool {
        // prompt_async parts accept data-URL file parts; that IS the serve
        // image transport.
        true
    }
    fn supports_effort(&self) -> bool {
        true
    }

    fn supported_permissions(&self) -> &'static [&'static str] {
        // serve has no mid-turn approval UI we show (permission.asked is
        // auto-answered): "auto"/"plan" reply "once" per ask; "bypass"
        // replies "always" so matching asks stop round-tripping for the
        // rest of the session — the serve-world equivalent of `run --auto`
        // (approve everything not explicitly denied; config denies never
        // reach us either way). "plan" selects the read-only plan agent in
        // the prompt body.
        &["auto", "plan", "bypass"]
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_usage;
    use serde_json::{json, Value};

    #[test]
    fn reported_total_wins_even_if_zero_or_the_only_counter() {
        let mut tokens = json!({
            "input": 90, "cache": {"read": 10}, "output": 20, "reasoning": 10, "total": 120
        });
        let usage = normalize_usage(&tokens);
        assert_eq!(
            usage,
            json!({
                "input_tokens": 90, "cache_read_input_tokens": 10, "output_tokens": 20,
                "reasoning_tokens": 10, "total_tokens": 120
            })
        );
        assert_eq!(normalize_usage(&usage), usage);
        tokens["total"] = json!(0);
        assert_eq!(normalize_usage(&tokens)["total_tokens"], 0);
        assert_eq!(
            normalize_usage(&json!({"total": 7.0})),
            json!({"total_tokens": 7})
        );
    }

    #[test]
    fn missing_or_invalid_totals_fall_back_to_valid_buckets_only() {
        let mut tokens = json!({"input": 90, "cache": {"read": 10}, "output": 20, "reasoning": 10});
        assert_eq!(normalize_usage(&tokens)["total_tokens"], 130);
        for invalid in [
            Value::Null,
            json!(-1),
            json!("120"),
            json!(1.5),
            json!(1_u64 << 53),
        ] {
            tokens["total"] = invalid;
            assert_eq!(normalize_usage(&tokens)["total_tokens"], 130);
        }
        tokens["total_tokens"] = json!(120);
        assert_eq!(normalize_usage(&tokens)["total_tokens"], 120);
        assert_eq!(normalize_usage(&json!({"total": false})), json!({}));
        let too_large = json!({"input": (1_u64 << 53) - 1, "output": 1});
        assert!(normalize_usage(&too_large).get("total_tokens").is_none());
    }
}
