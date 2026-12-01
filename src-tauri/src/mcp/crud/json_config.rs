use super::{duplicate_entry, form_field_error, missing_entry, Adapter, Target};
use crate::mcp::config::{claude_workspace_path, json_entry_version, workspace_key};
use crate::mcp::sources::SOURCE_CLAUDE_LOCAL;
use crate::mcp::{parse_json, McpError, McpServerInput, McpServerKeyValue};
use serde_json::{Map, Value};

type Object = Map<String, Value>;

fn object_at<'a>(
    parent: &'a mut Object,
    key: &str,
    create: bool,
) -> Result<&'a mut Object, McpError> {
    let value = if create {
        parent
            .entry(key.to_owned())
            .or_insert_with(|| Value::Object(Object::new()))
    } else {
        parent.get_mut(key).ok_or_else(missing_entry)?
    };
    value.as_object_mut().ok_or_else(|| form_field_error(key))
}

fn servers<'a>(
    target: &Target<'_>,
    root: &'a mut Value,
    create: bool,
) -> Result<&'a mut Object, McpError> {
    let mut parent = root
        .as_object_mut()
        .ok_or_else(|| McpError::format("invalid_config"))?;
    if target.source == SOURCE_CLAUDE_LOCAL {
        let workspace = target
            .workspace
            .ok_or_else(|| McpError::invalid("workspace_required"))?;
        let projects = object_at(parent, "projects", create)?;
        let key = match workspace_key(projects, workspace) {
            Some(key) => key,
            None if create => claude_workspace_path(workspace),
            None => return Err(missing_entry()),
        };
        parent = object_at(projects, &key, create)?;
    }
    object_at(
        parent,
        if target.adapter == Adapter::OpenCode {
            "mcp"
        } else {
            "mcpServers"
        },
        create,
    )
}

fn string(entry: &Object, key: &str) -> Result<String, McpError> {
    entry.get(key).map_or_else(
        || Ok(String::new()),
        |value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| form_field_error(key))
        },
    )
}

fn strings(entry: &Object, key: &str) -> Result<Vec<String>, McpError> {
    let Some(value) = entry.get(key) else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .ok_or_else(|| form_field_error(key))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| form_field_error(key))
        })
        .collect()
}

fn pairs(entry: &Object, key: &str) -> Result<Vec<McpServerKeyValue>, McpError> {
    let Some(value) = entry.get(key) else {
        return Ok(Vec::new());
    };
    value
        .as_object()
        .ok_or_else(|| form_field_error(key))?
        .iter()
        .map(|(name, value)| {
            Ok(McpServerKeyValue {
                key: name.clone(),
                value: value
                    .as_str()
                    .ok_or_else(|| form_field_error(key))?
                    .to_owned(),
            })
        })
        .collect()
}

fn read_form(adapter: Adapter, name: &str, entry: &Object) -> Result<McpServerInput, McpError> {
    let opencode = adapter == Adapter::OpenCode;
    let stored_type = string(entry, "type")?;
    let transport = match (opencode, stored_type.as_str()) {
        (true, "local") | (false, "stdio") => "stdio",
        (true, "remote") | (false, "http") => "http",
        (false, "sse") => "sse",
        (false, "") if entry.contains_key("command") && !entry.contains_key("url") => "stdio",
        (false, "")
            if adapter == Adapter::Omp && entry.contains_key("url") && !entry.contains_key("command") =>
        {
            "http"
        }
        _ => return Err(form_field_error("type")),
    };
    let (command, args) = if opencode && transport == "stdio" {
        let mut command = strings(entry, "command")?.into_iter();
        let binary = command.next().ok_or_else(|| form_field_error("command"))?;
        (binary, command.collect())
    } else {
        (string(entry, "command")?, strings(entry, "args")?)
    };
    Ok(McpServerInput {
        name: name.to_owned(),
        transport: transport.to_owned(),
        command,
        args,
        cwd: if adapter == Adapter::Omp {
            string(entry, "cwd")?
        } else {
            String::new()
        },
        env: pairs(entry, if opencode { "environment" } else { "env" })?,
        url: string(entry, "url")?,
        headers: pairs(entry, "headers")?,
        enabled: adapter == Adapter::Claude
            || entry
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
    })
}

fn set(entry: &mut Object, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        entry.insert(key.to_owned(), value);
    } else {
        entry.remove(key);
    }
}

fn json_pairs(items: &[McpServerKeyValue]) -> Option<Value> {
    (!items.is_empty()).then(|| {
        Value::Object(
            items
                .iter()
                .map(|item| (item.key.clone(), Value::String(item.value.clone())))
                .collect(),
        )
    })
}

fn apply_form(
    adapter: Adapter,
    entry: &mut Object,
    input: &McpServerInput,
    previous: Option<&McpServerInput>,
) {
    let opencode = adapter == Adapter::OpenCode;
    let local = input.transport == "stdio";
    let transport_changed = previous.is_some_and(|old| old.transport != input.transport);
    if transport_changed {
        let fields: &[_] = if local {
            &["url", "headers", "headersHelper", "oauth"]
        } else {
            &["command", "args", "env", "environment", "cwd"]
        };
        for key in fields {
            entry.remove(*key);
        }
        if adapter == Adapter::Omp {
            let fields = if local {
                ["auth", "headerPolicy"]
            } else {
                ["envPolicy", "envLiteralKeys"]
            };
            for key in fields {
                entry.remove(key);
            }
        }
    }
    let previous = previous.filter(|_| !transport_changed);
    if previous.is_none() {
        let stored_type = if opencode {
            if local {
                "local"
            } else {
                "remote"
            }
        } else {
            input.transport.as_str()
        };
        entry.insert("type".to_owned(), Value::String(stored_type.to_owned()));
    }
    if local {
        if opencode {
            if previous.is_none_or(|old| old.command != input.command || old.args != input.args) {
                let command = std::iter::once(&input.command)
                    .chain(&input.args)
                    .cloned()
                    .map(Value::String)
                    .collect();
                entry.insert("command".to_owned(), Value::Array(command));
            }
        } else {
            if previous.is_none_or(|old| old.command != input.command) {
                entry.insert("command".to_owned(), Value::String(input.command.clone()));
            }
            if previous.is_none_or(|old| old.args != input.args) {
                set(
                    entry,
                    "args",
                    (!input.args.is_empty()).then(|| {
                        Value::Array(input.args.iter().cloned().map(Value::String).collect())
                    }),
                );
            }
        }
        if previous.is_none_or(|old| old.env != input.env) {
            set(
                entry,
                if opencode { "environment" } else { "env" },
                json_pairs(&input.env),
            );
        }
        if adapter == Adapter::Omp && previous.is_none_or(|old| old.cwd != input.cwd) {
            set(
                entry,
                "cwd",
                (!input.cwd.is_empty()).then(|| Value::String(input.cwd.clone())),
            );
        }
    } else {
        if previous.is_none_or(|old| old.url != input.url) {
            entry.insert("url".to_owned(), Value::String(input.url.clone()));
        }
        if previous.is_none_or(|old| old.headers != input.headers) {
            set(entry, "headers", json_pairs(&input.headers));
        }
    }
}

fn serialize(root: &Value) -> Result<String, McpError> {
    let mut output = serde_json::to_string_pretty(root)
        .map_err(|error| McpError::internal(error.to_string()))?;
    output.push('\n');
    Ok(output)
}

pub(super) fn read(target: &Target<'_>, raw: &str, name: &str) -> Result<McpServerInput, McpError> {
    let mut root = parse_json(raw, &target.path.to_string_lossy())?;
    let entry = object_at(servers(target, &mut root, false)?, name, false)?;
    read_form(target.adapter, name, entry)
}

pub(super) fn entry_version(target: &Target<'_>, raw: &str, name: &str) -> Result<String, McpError> {
    let mut root = parse_json(raw, &target.path.to_string_lossy())?;
    Ok(json_entry_version(object_at(servers(target, &mut root, false)?, name, false)?))
}

pub(super) fn create(
    target: &Target<'_>,
    raw: &str,
    name: &str,
    input: &McpServerInput,
) -> Result<String, McpError> {
    let mut root = parse_json(raw, &target.path.to_string_lossy())?;
    let entries = servers(target, &mut root, true)?;
    if entries.contains_key(name) {
        return Err(duplicate_entry());
    }
    let mut entry = Object::new();
    apply_form(target.adapter, &mut entry, input, None);
    if matches!(target.adapter, Adapter::OpenCode | Adapter::Omp) {
        entry.insert("enabled".to_owned(), Value::Bool(input.enabled));
    }
    entries.insert(name.to_owned(), Value::Object(entry));
    serialize(&root)
}

pub(super) fn update(
    target: &Target<'_>,
    raw: &str,
    name: &str,
    input: &McpServerInput,
) -> Result<String, McpError> {
    let mut root = parse_json(raw, &target.path.to_string_lossy())?;
    let entry = object_at(servers(target, &mut root, false)?, name, false)?;
    let mut previous = read_form(target.adapter, name, entry)?;
    previous.enabled = input.enabled;
    if &previous == input {
        return Ok(raw.to_owned());
    }
    apply_form(target.adapter, entry, input, Some(&previous));
    serialize(&root)
}

pub(super) fn delete(target: &Target<'_>, raw: &str, name: &str) -> Result<String, McpError> {
    let mut root = parse_json(raw, &target.path.to_string_lossy())?;
    let entries = servers(target, &mut root, false)?;
    object_at(entries, name, false)?;
    entries.shift_remove(name);
    serialize(&root)
}
