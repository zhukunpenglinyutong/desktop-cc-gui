use serde_json::Value;

const MAX_SAFE_TOKENS: u64 = (1_u64 << 53) - 1;

pub(crate) fn token_count(value: &Value) -> Option<u64> {
    value.as_u64().filter(|&count| count <= MAX_SAFE_TOKENS)
}

/// ACP prompt bills and MiniMax exec use separate fresh/cache buckets.
/// Preserve independent counters even when the total or one bucket is absent.
pub(crate) fn disjoint_usage(raw: &Value) -> Option<Value> {
    let mut usage = serde_json::Map::new();
    for (name, aliases) in [
        ("totalTokens", &["totalTokens"][..]),
        ("inputTokens", &["inputTokens"][..]),
        ("outputTokens", &["outputTokens"][..]),
        ("cacheRead", &["cacheRead", "cacheReadTokens", "cachedReadTokens", "cache_read"][..]),
        ("cacheWrite", &["cacheWrite", "cacheWriteTokens", "cachedWriteTokens", "cache_write"][..]),
        ("reasoningTokens", &["reasoningTokens", "reasoningOutputTokens", "reasoning_tokens"][..]),
    ] {
        if let Some(n) = aliases.iter().find_map(|key| token_count(&raw[*key])) {
            usage.insert(name.into(), n.into());
        }
    }
    (!usage.is_empty()).then_some(Value::Object(usage))
}

/// Some ACP versions omit the aggregate. Never add reasoning to output
/// again or replace an explicit (including zero) provider total.
pub(crate) fn with_prompt_total(mut usage: Value) -> Value {
    if let (None, Some(input), Some(output)) = (
        usage.get("totalTokens"),
        usage["inputTokens"].as_u64(),
        usage["outputTokens"].as_u64(),
    ) {
        let total = input + output
            + usage["cacheRead"].as_u64().unwrap_or(0)
            + usage["cacheWrite"].as_u64().unwrap_or(0);
        if total <= MAX_SAFE_TOKENS {
            usage["totalTokens"] = total.into();
        }
    }
    usage
}

/// Standard usage fields are positive integers, sometimes sent as strings.
/// DSH also announces a fallback window separately via request/context.
pub(super) fn attach_context_window(usage: Value, fallback: Option<i64>) -> Value {
    with_window_parser(usage, fallback, |s| s.parse().ok())
}

pub(super) fn with_window_parser(
    mut usage: Value,
    fallback: Option<i64>,
    parse: impl FnOnce(&str) -> Option<i64>,
) -> Value {
    let Some(fields) = usage.as_object_mut() else {
        return usage;
    };
    // An explicit canonical field wins, even if null or unparseable.
    if fields.contains_key("model_context_window") {
        return usage;
    }
    let reported = fields
        .get("context_window")
        .or_else(|| fields.get("contextWindow"))
        .and_then(|v| match v {
            Value::String(s) => parse(s),
            _ => v.as_i64(),
        });
    if let Some(window) = reported.filter(|&w| w > 0).or(fallback.filter(|&w| w > 0)) {
        fields.insert("model_context_window".into(), window.into());
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn window_alias_order_and_host_fallback_are_preserved() {
        let canonical = json!({"model_context_window":null, "contextWindow":200});
        assert_eq!(
            attach_context_window(canonical.clone(), Some(20)),
            canonical
        );
        assert_eq!(attach_context_window(Value::Null, Some(20)), Value::Null);
        for (mut usage, fallback, window) in [
            (
                json!({"context_window":"123","contextWindow":200}),
                Some(20),
                Some(123),
            ),
            (json!({"contextWindow":456}), None, Some(456)),
            (
                json!({"context_window":0,"contextWindow":200}),
                Some(20),
                Some(20),
            ),
            (json!({"contextWindow":"1M"}), None, None),
            (json!({"context_window":" 123 "}), Some(-3), None),
            (json!({"context_window":123.4}), Some(0), None),
        ] {
            let actual = attach_context_window(usage.clone(), fallback);
            if let Some(n) = window {
                usage["model_context_window"] = json!(n);
            }
            assert_eq!(actual, usage);
        }
    }
}
