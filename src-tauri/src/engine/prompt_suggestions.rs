//! 原生预测的边界契约：不发用户消息、不落盘、不增加模型工具权限。

use super::SendRequest;
use serde_json::{json, Value};

pub(super) const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
pub(super) const CLAUDE_INIT_REQUEST_ID: &str = "ccgui-prompt-suggestions";
const MAX_TEXT_CHARS: usize = 1000;

// 在 prepare_launch 对 native_compact 做引擎适配之前判断，Claude 也会收到应用内 /compact。
pub(super) fn user_chat(source: Option<&str>, native_compact: Option<bool>) -> bool {
    source == Some("user") && native_compact != Some(true)
}

pub(super) fn enabled_for(engine: &str, req: &SendRequest, user_chat: bool) -> bool {
    if !user_chat
        || req.no_tools
        || req.native_compact
        || req.allowed_tools.is_some()
        || req.permission.as_deref() == Some("plan")
        || !matches!(engine, "claude" | "codex")
    {
        return false;
    }
    enabled()
}

pub(super) fn enabled() -> bool {
    match crate::settings::read_settings() {
        Ok(settings) => settings.prompt_suggestions == Some(true),
        // 设置不可读时关闭辅助功能，正常聊天仍可继续；不输出路径或配置内容。
        Err(_) => false,
    }
}

pub(super) fn normalize(text: Option<&str>) -> Option<String> {
    let raw = text?.trim();
    if raw.is_empty()
        || raw.chars().count() > MAX_TEXT_CHARS
        || raw
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return None;
    }
    // 将多行建议折叠为单行，避免空输入框的 ::after 灰字被换行撑高。
    let normalized = raw
        .split(['\r', '\n', '\u{2028}', '\u{2029}'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Some(normalized)
}

/// SDK 初始化参数：旧 CLI 忽略它不认识的可选字段，不传未知启动参数。
pub(super) fn claude_payload(user_payload: &str) -> String {
    let init = json!({
        "type": "control_request", "request_id": CLAUDE_INIT_REQUEST_ID,
        "request": {"subtype": "initialize", "promptSuggestions": true}
    });
    format!("{init}\n{user_payload}")
}

/// initialize 是进程级能力。只改当前 CLI 的临时环境，不写入用户设置。
/// 空字符串恢复 CLI 默认判断，不能强制设 true 绕过 CLI 的额度保护。
pub(super) fn claude_prediction_control(allowed: bool) -> String {
    let value = if allowed {
        // 只恢复明确的布尔偏好，不能把任意环境变量内容写入控制帧。
        match std::env::var("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "false" | "0" | "no" | "off" => "false",
            _ => "",
        }
    } else {
        "false"
    };
    json!({
        "type": "control_request",
        "request_id": uuid::Uuid::new_v4().to_string(),
        "request": {
            "subtype": "apply_flag_settings",
            "settings": { "env": { "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION": value } }
        }
    })
    .to_string()
}

/// None = 不属于请求；Some(None) = 本次已结束但无建议（失败 / 主动抑制）。
pub(super) fn codex_result(value: &Value, thread: &str, turn: &str) -> Option<Option<String>> {
    if value.get("id").is_some_and(|id| !id.is_null())
        || value.get("method").and_then(Value::as_str) != Some("thread/prediction/updated")
    {
        return None;
    }
    let params = value.get("params")?;
    if params.get("threadId").and_then(Value::as_str) != Some(thread)
        || params.get("sourceTurnId").and_then(Value::as_str) != Some(turn)
    {
        return None;
    }
    let result = params.get("result")?;
    match result.get("type").and_then(Value::as_str) {
        Some("completed") => Some(normalize(result.get("text").and_then(Value::as_str))),
        Some("failed") => Some(None),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prompt_suggestions_require_an_explicit_user_chat() {
        assert!(user_chat(Some("user"), Some(false)));
        assert!(!user_chat(Some("user"), Some(true)));
        for source in [
            None,
            Some("plugin"),
            Some("compact"),
            Some("autoResume"),
            Some("unknown"),
        ] {
            assert!(!user_chat(source, None));
        }
    }

    #[test]
    fn suggestion_text_validates_without_cutting_unicode() {
        assert_eq!(normalize(Some(" 继续检查😀 ")), Some("继续检查😀".into()));
        assert_eq!(
            normalize(Some("继续修复\r\n\n  并运行测试😀  ")),
            Some("继续修复 并运行测试😀".into())
        );
        assert_eq!(
            normalize(Some("检查\u{2028}构建\u{2029}结果")),
            Some("检查 构建 结果".into())
        );
        assert_eq!(normalize(Some(&"😀".repeat(1000))), Some("😀".repeat(1000)));
        assert_eq!(normalize(Some(&"😀".repeat(1001))), None);
        assert_eq!(normalize(Some("bad\0text")), None);
        assert_eq!(normalize(Some("   ")), None);
        assert_eq!(normalize(None), None);
    }
    #[test]
    fn claude_initialize_is_a_control_request_not_a_user_prompt() {
        let payload = claude_payload("{\"type\":\"user\"}\n");
        let lines: Vec<_> = payload.lines().collect();
        let frame: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(frame["type"], "control_request");
        assert_eq!(frame["request"]["subtype"], "initialize");
        assert_eq!(frame["request"]["promptSuggestions"], true);
        assert_eq!(lines[1], "{\"type\":\"user\"}");
    }
    #[test]
    fn codex_predictions_are_bound_to_thread_and_source_turn() {
        let notification = json!({"method":"thread/prediction/updated","params":{
            "threadId":"s1","sourceTurnId":"t1","result":{"type":"completed","text":"继续检查😀"}
        }});
        assert_eq!(
            codex_result(&notification, "s1", "t1"),
            Some(Some("继续检查😀".into()))
        );
        assert_eq!(codex_result(&notification, "s2", "t1"), None);
        assert_eq!(codex_result(&notification, "s1", "t2"), None);
        let mut request = notification.clone();
        request["id"] = json!(42);
        assert_eq!(codex_result(&request, "s1", "t1"), None);
        let empty = json!({"method":"thread/prediction/updated","params":{
            "threadId":"s1","sourceTurnId":"t1","result":{"type":"completed","text":null}
        }});
        assert_eq!(codex_result(&empty, "s1", "t1"), Some(None));
        let failed = json!({"method":"thread/prediction/updated","params":{
            "threadId":"s1","sourceTurnId":"t1","result":{"type":"failed"}
        }});
        assert_eq!(codex_result(&failed, "s1", "t1"), Some(None));
    }
}
