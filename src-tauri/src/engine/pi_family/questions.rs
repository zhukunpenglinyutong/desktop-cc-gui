use super::*;

/// 构造 omp rpc-ui 的提问应答帧。answers 是 UI 的 map(渲染题文 → 选中
/// label 或自由文本);omp 的降级链一次一题,取唯一的值。None = 用户忽略
/// (cancelled,CLI 侧按用户取消继续)。
pub(crate) fn extension_ui_answer_frame(
    method: &str,
    request_id: &str,
    answers: Option<&Value>,
) -> Value {
    let answer = answers
        .and_then(Value::as_object)
        .and_then(|map| map.values().next());
    let Some(answer) = answer else {
        return serde_json::json!({
            "type": "extension_ui_response",
            "id": request_id,
            "cancelled": true,
        });
    };
    // select/input/editor 的应答都是单个字符串;数组只可能来自 UI 的
    // 多选卡片(omp 的 select 帧是单选),兜底拼接。
    let text = match answer {
        Value::String(s) => s.clone(),
        Value::Array(labels) => labels
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    };
    if method == "confirm" {
        return serde_json::json!({
            "type": "extension_ui_response",
            "id": request_id,
            "confirmed": text == CONFIRM_YES_LABEL,
        });
    }
    serde_json::json!({
        "type": "extension_ui_response",
        "id": request_id,
        "value": text,
    })
}

/// omp rpc-ui 的提问/输入对话框桥。AskTool 在没有 askDialog 帧的 rpc-ui 下
/// 退化为逐题 select/editor 链(多选是 CLI 侧的多轮 select 循环),所以线
/// 上只有单选与自由文本;每个需应答的 method 映射为一张问题卡,应答帧由
/// `extension_ui_answer_frame` 构造。cancel 是撤销通知(无需应答,关掉卡片即可);
/// notify/setStatus/setWidget 等 fire-and-forget method 不在此出现。
pub(super) fn parse_ui_request(value: &Value, out: &mut Vec<EngineEvent>) {
    let method = value.get("method").and_then(Value::as_str).unwrap_or("");
    if method == "cancel" {
        if let Some(target) = value.get("targetId").and_then(Value::as_str) {
            out.push(EngineEvent::QuestionSettled {
                request_id: target.to_string(),
            });
        }
        return;
    }
    let id = value.get("id").and_then(Value::as_str).unwrap_or("");
    if id.is_empty() {
        return;
    }
    let title = value
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let (question, options) = match method {
        "select" => {
            let labels = value
                .get("options")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            // optionDetails 与 options 位置对齐,只携带 description。
            let details = value.get("optionDetails").and_then(Value::as_array);
            let options: Vec<Value> = labels
                .iter()
                .enumerate()
                .filter_map(|(index, label)| {
                    let label = label.as_str()?;
                    let description = details
                        .and_then(|d| d.get(index))
                        .and_then(|d| d.get("description"))
                        .and_then(Value::as_str);
                    Some(match description {
                        Some(d) => serde_json::json!({ "label": label, "description": d }),
                        None => serde_json::json!({ "label": label }),
                    })
                })
                .collect();
            if options.is_empty() {
                return;
            }
            (title, options)
        }
        "confirm" => {
            let message = value.get("message").and_then(Value::as_str).unwrap_or("");
            let question = if message.is_empty() {
                title
            } else {
                format!("{title}\n\n{message}")
            };
            (
                question,
                vec![
                    serde_json::json!({ "label": CONFIRM_YES_LABEL }),
                    serde_json::json!({ "label": "取消" }),
                ],
            )
        }
        // input/editor 是自由文本:卡片的自由输入框承担,无选项。
        "input" | "editor" => (title, Vec::new()),
        _ => return,
    };
    out.push(EngineEvent::Question {
        request_id: id.to_string(),
        tool_use_id: None,
        input: serde_json::json!({
            "questions": [{
                "question": question,
                "header": "提问",
                "multiSelect": false,
                "options": options,
            }],
            // 应答侧只需要 method 来决定响应帧形状;id 就是 request_id。
            "extui": { "method": method },
        }),
    });
}
