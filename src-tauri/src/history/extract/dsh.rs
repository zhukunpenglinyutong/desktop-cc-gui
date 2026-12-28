use super::{content_text, text_of_parts, type_str, LineRow, LineRows, Value};

/// dsh 的 `user/message` 里**用户真正输入**的文本；注入的运行时上下文与空文本返回
/// `None`（那一行不算可见 user 消息）。
///
/// 这个判据**必须只有一份定义**：提取器（`extract_dsh_line`）用它决定哪一行产出可见
/// user 消息。分叉切点**不再**单独调用它——切点走 `user_row_lines("dsh", …)`，与解析器
/// 共用同一条流水线，这样"第几条可见 user 消息"与"第几轮"的口径天然一致（dsh 的一轮里
/// 可以有多条可见 user 消息，两者本就**不是一回事**）。
pub(crate) fn dsh_user_message_text(value: &Value) -> Option<String> {
    if type_str(value) != "user/message" {
        return None;
    }
    let text = content_text(value.get("data").and_then(|d| d.get("content")));
    // Skip injected runtime context / system reminders — not user text.
    let trimmed = text.trim();
    if trimmed.starts_with("<system-reminder>") || trimmed.starts_with("Current runtime context") {
        return None;
    }
    if trimmed.is_empty() {
        return None;
    }
    Some(text)
}

pub(super) fn extract_dsh_line(value: &Value) -> LineRows {
    let line_type = type_str(value);
    let ts = value
        .get("time")
        .and_then(Value::as_i64)
        .map(|ms| ms.to_string());
    match line_type {
        "user/message" => match dsh_user_message_text(value) {
            None => Vec::new(),
            Some(text) => vec![LineRow::new("user", text, ts)],
        },
        "assistant/message" => {
            let content = value
                .get("data")
                .and_then(|d| d.get("message"))
                .and_then(|m| m.get("content"));
            let text = match content {
                Some(Value::Array(parts)) => text_of_parts(parts, true, ""),
                other => content_text(other),
            };
            if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![LineRow::new("assistant", text, ts)]
            }
        }
        _ => Vec::new(),
    }
}
