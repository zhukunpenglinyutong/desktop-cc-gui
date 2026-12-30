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

    fn count(value: &Value) -> Option<u64> {
        let n = value.as_f64()?;
        (n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n)).then_some(n as u64)
    }

    let mut usage = Map::new();
    let mut total = 0;
    for (name, raw) in [
        ("input_tokens", tokens.get("input").unwrap_or(&tokens["input_tokens"])),
        ("output_tokens", tokens.get("output").unwrap_or(&tokens["output_tokens"])),
        ("reasoning_tokens", tokens.get("reasoning").unwrap_or(&tokens["reasoning_tokens"])),
        ("cache_read_input_tokens", tokens["cache"].get("read").unwrap_or(&tokens["cache_read_input_tokens"])),
        ("cache_creation_input_tokens", tokens["cache"].get("write").unwrap_or(&tokens["cache_creation_input_tokens"])),
    ] {
        if let Some(n) = count(raw) {
            usage.insert(name.into(), Value::from(n));
            total += n;
        }
    }
    // Each of the five buckets is at most 2^53 - 1, so the sum fits u64.
    if !usage.is_empty() {
        usage.insert("total_tokens".into(), Value::from(total));
    }
    if let Some(window) = tokens.get("model_context_window").filter(|w| !w.is_null()) {
        usage.insert("model_context_window".into(), window.clone());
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
