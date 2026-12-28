use super::*;

/// Park a server-side question: surface the card and stash the answer
/// context (HTTP reply needs origin + requestId + the original questions for
/// answer ordering) under the same request id.
pub(super) fn park_question(
    core: &TurnCore,
    state: &mut TurnState,
    properties: &Value,
    server: &ServerHandle,
    directory: &str,
) {
    let request_id = properties
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let questions = render_questions(properties);
    if request_id.is_empty() || questions.is_empty() {
        return;
    }
    core.dispatch_event(
        state,
        EngineEvent::Question {
            request_id: request_id.clone(),
            tool_use_id: None,
            input: json!({ "questions": questions }),
        },
    );
    // dispatch_event parked the render input; overwrite with the answer
    // context the answer command actually needs.
    if let Some(entry) = core.registry.get(&core.run_id) {
        if let Ok(mut parked) = entry.questions.lock() {
            let mut context = server.to_json();
            context["directory"] = json!(directory);
            context["requestId"] = properties.get("id").cloned().unwrap_or(Value::Null);
            context["request"] = properties.clone();
            parked.insert(request_id, json!({ "opencode": context }));
        }
    }
}

/// Park a v2 `form.created`: render its fields as a question card and stash
/// the original form for the answer command's keyboard/type-aware reply.
pub(super) async fn park_form(
    core: &TurnCore,
    state: &mut TurnState,
    form: &Value,
    server: &ServerHandle,
    directory: &str,
) -> Result<(), String> {
    let session_id = form
        .get("sessionID")
        .and_then(Value::as_str)
        .ok_or_else(|| "opencode form is missing its session ID".to_string())?;
    let request_id = form
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let questions = form_questions(form);
    if request_id.is_empty() {
        return Err("opencode form is missing its request ID".to_string());
    }
    if questions.is_empty() {
        let path = format!("/api/session/{session_id}/form/{request_id}");
        return server.delete(&path, directory).await;
    }
    core.dispatch_event(
        state,
        EngineEvent::Question {
            request_id: request_id.clone(),
            tool_use_id: None,
            input: json!({ "questions": questions }),
        },
    );
    if let Some(entry) = core.registry.get(&core.run_id) {
        if let Ok(mut parked) = entry.questions.lock() {
            let mut context = server.to_json();
            context["directory"] = json!(directory);
            context["formId"] = json!(request_id);
            context["sessionID"] = json!(session_id);
            context["form"] = form.clone();
            parked.insert(request_id, json!({ "opencode": context }));
        }
    }
    Ok(())
}

fn form_question(field: &Value) -> String {
    let title = field.get("title").and_then(Value::as_str).unwrap_or("");
    let description = field
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !description.is_empty() {
        description.to_string()
    } else if !title.is_empty() {
        title.to_string()
    } else {
        field
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }
}

pub(super) fn form_questions(form: &Value) -> Vec<Value> {
    let Some(fields) = form.get("fields").and_then(Value::as_array) else {
        return Vec::new();
    };
    let form_title = form.get("title").and_then(Value::as_str).unwrap_or("提问");
    fields
        .iter()
        .filter(|field| field.get("hidden").and_then(Value::as_bool) != Some(true))
        .map(|field| {
            let field_type = field.get("type").and_then(Value::as_str).unwrap_or("string");
            let title = field.get("title").and_then(Value::as_str).unwrap_or("");
            let mut options: Vec<Value> = field
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .map(|option| {
                            json!({
                                "label": option.get("label").and_then(Value::as_str).unwrap_or(""),
                                "description": option.get("description").cloned().unwrap_or(Value::Null),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if field_type == "boolean" {
                options = vec![json!({ "label": "true" }), json!({ "label": "false" })];
            }
            json!({
                "question": form_question(field),
                "answerKey": field.get("key"),
                "required": field.get("required").and_then(Value::as_bool).unwrap_or(false),
                "allowOther": field_type != "boolean",
                "header": if title.is_empty() { form_title } else { title },
                "multiSelect": field_type == "multiselect",
                "options": options,
            })
        })
        .collect()
}

/// Build the v2 `Form.Reply` body from the UI's answer map (protocol
/// field key → label(s) or free-form text), converting to the field's declared type.
pub(crate) fn form_reply_body(form: &Value, answers: &Value) -> Option<Value> {
    let fields = form.get("fields").and_then(Value::as_array)?;
    let map = answers.as_object()?;
    let mut answer = serde_json::Map::new();
    for field in fields {
        if field.get("hidden").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(key) = field.get("key").and_then(Value::as_str) else {
            continue;
        };
        let Some(raw) = map.get(key) else {
            continue;
        };
        let field_type = field
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("string");
        let value = match field_type {
            "multiselect" => {
                let values: Vec<Value> = match raw {
                    Value::Array(items) => items
                        .iter()
                        .map(|item| json!(option_value(field, &answer_text(item))))
                        .collect(),
                    Value::String(text) => vec![json!(option_value(field, text))],
                    _ => Vec::new(),
                };
                Value::Array(values)
            }
            "boolean" => match raw {
                Value::Bool(value) => json!(value),
                Value::String(text) => json!(text.parse::<bool>().ok()?),
                _ => return None,
            },
            "integer" => {
                let text = answer_text(raw);
                json!(text.trim().parse::<i64>().ok()?)
            }
            "number" => {
                let text = answer_text(raw);
                json!(text.trim().parse::<f64>().ok()?)
            }
            _ => json!(option_value(field, &answer_text(raw))),
        };
        answer.insert(key.to_string(), value);
    }
    Some(json!({ "answer": Value::Object(answer) }))
}

/// The UI only carries option labels, but `Form.Reply` expects each option's
/// `value`. Free-form text (and a `custom` option) has no matching label and
/// passes through unchanged.
fn option_value(field: &Value, label: &str) -> String {
    field
        .get("options")
        .and_then(Value::as_array)
        .and_then(|options| {
            options.iter().find_map(|option| {
                let option_label = option.get("label").and_then(Value::as_str)?;
                if option_label != label {
                    return None;
                }
                option
                    .get("value")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| Some(label.to_string()))
            })
        })
        .unwrap_or_else(|| label.to_string())
}

fn answer_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Array(items) => items.first().map(answer_text).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Project a `question.asked` payload onto the card spec: `multiple` →
/// `multiSelect`, options pass through. `custom` needs nothing — the card
/// always offers free-form input. The answer command re-derives answer keys
/// from the parked original through this same mapping.
pub(super) fn render_questions(properties: &Value) -> Vec<Value> {
    let Some(questions) = properties.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    questions
        .iter()
        .map(|question| {
            json!({
                "question": question.get("question").and_then(Value::as_str).unwrap_or(""),
                "header": question.get("header").and_then(Value::as_str).unwrap_or("提问"),
                "multiSelect": question.get("multiple").and_then(Value::as_bool).unwrap_or(false),
                "options": question.get("options").cloned().unwrap_or_else(|| json!([])),
            })
        })
        .collect()
}

/// Build the `/question/:requestID/reply` body from the UI's answer map
/// (rendered question text → label(s) or free-form text): one string array
/// per question, in the original order; free text travels as its own entry
/// (opencode treats unknown labels as custom text).
/// `request` is the parked `question.asked` properties object.
pub(crate) fn reply_answers(request: &Value, answers: &Value) -> Option<Vec<Vec<String>>> {
    let rendered = render_questions(request);
    let questions = request.get("questions").and_then(Value::as_array)?;
    let map = answers.as_object()?;
    let mut out = Vec::new();
    for (index, _) in questions.iter().enumerate() {
        let key = rendered
            .get(index)
            .and_then(|r| r.get("question"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let selected: Vec<String> = match map.get(key) {
            Some(Value::Array(labels)) => labels
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            Some(Value::String(text)) => vec![text.clone()],
            _ => Vec::new(),
        };
        out.push(selected);
    }
    Some(out)
}
