use super::*;

// ==================== ACP permission ask <-> QuestionCard bridge ====================

pub(super) fn permission_cancelled(rpc_id: &Value) -> Value {
    jsonrpc_result_response(rpc_id, json!({ "outcome": { "outcome": "cancelled" } }))
}

/// Project an ACP `session/request_permission` ask into a question card.
/// Without `--auto-approve`, OMP raises this ask for tools its config wants
/// confirmed (`allow_once / allow_always / reject_once / reject_always`), and
/// the choice is the user's. `Err` carries the frame that releases an ask
/// with nothing to choose, which no card could ever answer.
pub(crate) fn permission_to_question(
    rpc_id: &Value,
    params: &Value,
    daemon_id: u64,
) -> Result<(String, Value, Option<String>), Value> {
    let Some(options) = params.get("options").and_then(Value::as_array) else {
        return Err(permission_cancelled(rpc_id));
    };
    let mut choices = Vec::new();
    let mut option_ids = Map::new();
    let mut option_kinds = Map::new();
    for option in options {
        let Some(id) = option
            .get("optionId")
            .or_else(|| option.get("option_id"))
            .or_else(|| option.get("id"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let kind = option
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let label = option
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .or(Some(kind).filter(|kind| !kind.is_empty()))
            .unwrap_or(id)
            .to_string();
        if option_ids.contains_key(&label) {
            continue;
        }
        option_ids.insert(label.clone(), json!(id));
        if !kind.is_empty() {
            option_kinds.insert(label.clone(), json!(kind));
        }
        // Do not leak raw protocol kinds (`allow_once` etc.) into `description`;
        // the frontend localizes `ompAcpPermission.kinds` into readable hints.
        choices.push(json!({ "label": label }));
    }
    if choices.is_empty() {
        return Err(permission_cancelled(rpc_id));
    }
    let tool_call = params.get("toolCall");
    // Empty when OMP omits a title: the frontend fills a localized fallback
    // via i18n instead of hardcoding one locale in Rust.
    let question = tool_call
        .and_then(|call| call.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let tool_use_id = tool_call
        .and_then(|call| call.get("toolCallId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    // Daemon id in the key: a draining and a current daemon number their
    // JSON-RPC requests independently.
    let request_id = format!(
        "omp-acp-perm-{daemon_id}-{}",
        jsonrpc_id_key(rpc_id).unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
    );
    let input = json!({
        "questions": [{
            "question": question,
            "header": "OMP",
            "multiSelect": false,
            "options": choices,
        }],
        "ompAcpPermission": {
            "rpcId": rpc_id,
            "daemonId": daemon_id,
            "options": option_ids,
            "kinds": option_kinds,
        },
    });
    Ok((request_id, input, tool_use_id))
}

/// Reply frame for one parked permission ask: the option the user picked
/// (answers map question text → option label); dismissing the card cancels,
/// which OMP treats as "don't run it".
pub(crate) fn permission_answer_frame(
    parked: &Value,
    answers: Option<&Value>,
) -> Result<Value, String> {
    let id = parked
        .get("rpcId")
        .filter(|id| !id.is_null())
        .ok_or_else(|| "OMP permission context is missing rpcId".to_string())?;
    let Some(answers) = answers else {
        return Ok(permission_cancelled(id));
    };
    let map = answers
        .as_object()
        .ok_or_else(|| "OMP permission answers must be an object".to_string())?;
    let option_ids = parked
        .get("options")
        .and_then(Value::as_object)
        .ok_or_else(|| "OMP permission context is missing its option map".to_string())?;
    let label = map
        .values()
        .filter_map(Value::as_str)
        .next()
        .ok_or_else(|| "OMP permission answer must carry the chosen option label".to_string())?;
    let option_id = option_ids
        .get(label)
        .and_then(Value::as_str)
        .ok_or_else(|| {
            format!("OMP only accepts the declared options for this ask (unknown `{label}`)")
        })?;
    Ok(jsonrpc_result_response(
        id,
        json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
    ))
}

// ==================== ACP elicitation <-> QuestionCard bridge ====================

const OTHER_SUFFIX: &str = "__other";

/// Project an OMP ACP `elicitation/create` (`mode: "form"`) request into a
/// CCGUI `EngineEvent::Question` payload + `ompAcpElicitation` answer context.
/// Covers OMP's `askDialog` (multi-question, single/multi-select + `__other`),
/// `select`, `confirm`, `input`/`editor`, and generic `formDialog`.
pub(crate) fn elicitation_to_question(rpc_id: &Value, params: &Value) -> Option<(String, Value)> {
    if params.get("mode").and_then(Value::as_str) != Some("form") {
        return None;
    }
    let props = params
        .get("requestedSchema")
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)?;
    if props.is_empty() {
        return None;
    }
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");

    let mut primary_keys: Vec<String> = props
        .keys()
        .filter(|k| {
            if let Some(base) = k.strip_suffix(OTHER_SUFFIX) {
                !props.contains_key(base)
            } else {
                true
            }
        })
        .cloned()
        .collect();
    primary_keys.sort_by(|a, b| sort_field_key(a).cmp(&sort_field_key(b)));

    let mut questions = Vec::new();
    let mut fields = Vec::new();

    for key in primary_keys {
        let Some(prop) = props.get(&key) else {
            continue;
        };
        let other_key = {
            let candidate = format!("{key}{OTHER_SUFFIX}");
            props.contains_key(&candidate).then_some(candidate)
        };

        let (question, field) = form_field(&key, prop, message, other_key);
        questions.push(question);
        fields.push(field);
    }

    if questions.is_empty() {
        return None;
    }

    let request_id = format!(
        "omp-acp-elicit-{}",
        jsonrpc_id_key(rpc_id).unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
    );
    let input = json!({
        "questions": questions,
        "ompAcpElicitation": {
            "rpcId": rpc_id,
            "fields": fields,
        }
    });
    Some((request_id, input))
}

fn form_field(key: &str, prop: &Value, message: &str, other_key: Option<String>) -> (Value, Value) {
    let prop_type = prop.get("type").and_then(Value::as_str).unwrap_or("string");
    let title = prop
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let description = prop
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let question_text = if key == "value" && !message.is_empty() {
        message.to_string()
    } else if let Some(t) = title {
        t.to_string()
    } else if !message.is_empty() {
        message.to_string()
    } else {
        key.to_string()
    };
    let header = if key == "value" {
        "提问".to_string()
    } else {
        description.unwrap_or("提问").to_string()
    };

    let mut field = if prop_type == "boolean" {
        json!({"key":key,"question":question_text})
    } else {
        json!({"key":key,"otherKey":other_key,"question":question_text})
    };
    let multi = prop_type == "array";
    let options = if prop_type == "boolean" {
        field["kind"] = json!("boolean");
        json!([{"label":CONFIRM_YES_LABEL},{"label":"取消"}])
    } else {
        let choice_schema = if multi {
            prop.get("items").unwrap_or(prop)
        } else {
            prop
        };
        let choices = extract_schema_choices(choice_schema);
        if multi || !choices.is_empty() {
            let options = choices_to_options(&choices);
            field["kind"] = json!(if multi { "multi" } else { "single" });
            field["choices"] = Value::Array(choices);
            Value::Array(options)
        } else {
            field["kind"] = json!(if matches!(prop_type, "number" | "integer") {
                "number"
            } else {
                "string"
            });
            json!([])
        }
    };
    let question = json!({
        "question":question_text,
        "header":header,
        "multiSelect":multi,
        "options":options,
    });
    (question, field)
}

fn sort_field_key(key: &str) -> (u8, usize, String) {
    if let Some(rest) = key.strip_prefix('q') {
        let base = rest.strip_suffix(OTHER_SUFFIX).unwrap_or(rest);
        if let Ok(index) = base.parse::<usize>() {
            return (0, index, key.to_string());
        }
    }
    (1, 0, key.to_string())
}

fn extract_schema_choices(schema: &Value) -> Vec<Value> {
    if let Some(items) = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
    {
        return items
            .iter()
            .filter_map(|item| {
                let value = item.get("const").and_then(Value::as_str)?;
                let label = item
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(value);
                let description = item
                    .get("description")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty());
                Some(json!({
                    "value": value,
                    "label": label,
                    "description": description,
                }))
            })
            .collect();
    }
    if let Some(items) = schema.get("enum").and_then(Value::as_array) {
        return items
            .iter()
            .filter_map(|item| {
                let value = item.as_str()?;
                Some(json!({ "value": value, "label": value }))
            })
            .collect();
    }
    Vec::new()
}

fn choices_to_options(choices: &[Value]) -> Vec<Value> {
    choices
        .iter()
        .filter_map(|choice| {
            let label = choice.get("label").and_then(Value::as_str)?;
            match choice.get("description").and_then(Value::as_str) {
                Some(desc) => Some(json!({ "label": label, "description": desc })),
                None => Some(json!({ "label": label })),
            }
        })
        .collect()
}

/// Build the JSON-RPC `CreateElicitationResponse` frame for a parked
/// `ompAcpElicitation` question card.
pub(crate) fn answer_frame(parked: &Value, answers: Option<&Value>) -> Result<Value, String> {
    let rpc_id = parked
        .get("rpcId")
        .filter(|id| !id.is_null())
        .ok_or_else(|| "OMP ACP elicitation context missing rpcId".to_string())?;
    let Some(answers) = answers else {
        return Ok(jsonrpc_result_response(
            rpc_id,
            json!({ "action": "cancel" }),
        ));
    };
    let answer_map = answers
        .as_object()
        .ok_or_else(|| "OMP ACP elicitation answers must be an object".to_string())?;
    let fields = parked
        .get("fields")
        .and_then(Value::as_array)
        .ok_or_else(|| "OMP ACP elicitation context missing fields".to_string())?;

    let mut content = Map::new();
    let single_field = fields.len() == 1;
    for field in fields {
        insert_answer(&mut content, field, answer_map, single_field)?;
    }

    Ok(jsonrpc_result_response(
        rpc_id,
        json!({ "action": "accept", "content": content }),
    ))
}

fn insert_answer(
    content: &mut Map<String, Value>,
    field: &Value,
    answer_map: &Map<String, Value>,
    single_field: bool,
) -> Result<(), String> {
    let key = field
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| "elicitation field missing key".to_string())?;
    let question = field.get("question").and_then(Value::as_str).unwrap_or(key);
    let kind = field
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("string");
    let other_key = field.get("otherKey").and_then(Value::as_str);
    let choices = field
        .get("choices")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let raw_answer = answer_map
        .get(question)
        .or_else(|| single_field.then(|| answer_map.values().next()).flatten());
    let Some(raw_answer) = raw_answer else {
        return Ok(());
    };

    match kind {
        "boolean" => {
            let text = answer_as_text(raw_answer);
            content.insert(key.to_string(), Value::Bool(text == CONFIRM_YES_LABEL));
        }
        "number" => {
            let text = answer_as_text(raw_answer);
            if let Ok(n) = text.trim().parse::<i64>() {
                content.insert(key.to_string(), json!(n));
            } else if let Ok(n) = text.trim().parse::<f64>() {
                content.insert(key.to_string(), json!(n));
            } else {
                content.insert(key.to_string(), Value::String(text));
            }
        }
        "single" => {
            let text = answer_as_text(raw_answer);
            if let Some(matched) = match_choice(&choices, &text) {
                content.insert(key.to_string(), Value::String(matched));
            } else if let Some(other) = other_key {
                content.insert(other.to_string(), Value::String(text));
            } else {
                content.insert(key.to_string(), Value::String(text));
            }
        }
        "multi" => {
            insert_multi_answer(content, key, other_key, raw_answer, &choices);
        }
        _ => {
            content.insert(key.to_string(), Value::String(answer_as_text(raw_answer)));
        }
    }

    Ok(())
}

fn insert_multi_answer(
    content: &mut Map<String, Value>,
    key: &str,
    other_key: Option<&str>,
    raw_answer: &Value,
    choices: &[Value],
) {
    let items = match raw_answer {
        Value::Array(arr) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>(),
        Value::String(s) if !s.trim().is_empty() => vec![s.clone()],
        _ => Vec::new(),
    };
    let mut selected = Vec::new();
    let mut custom = Vec::new();
    for item in items {
        if let Some(matched) = match_choice(choices, &item) {
            selected.push(Value::String(matched));
        } else if !item.trim().is_empty() {
            custom.push(item);
        }
    }
    content.insert(key.to_string(), Value::Array(selected));
    if !custom.is_empty() {
        if let Some(other) = other_key {
            content.insert(other.to_string(), Value::String(custom.join(", ")));
        }
    }
}

fn answer_as_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn match_choice(choices: &[Value], text: &str) -> Option<String> {
    choices.iter().find_map(|choice| {
        let value = choice.get("value").and_then(Value::as_str)?;
        let label = choice.get("label").and_then(Value::as_str).unwrap_or(value);
        (text == label || text == value).then(|| value.to_string())
    })
}
