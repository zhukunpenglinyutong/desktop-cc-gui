use serde_json::Value;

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
