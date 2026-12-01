use super::{form_field_error, missing_entry};
use crate::mcp::{McpError, McpServerInput, McpServerKeyValue};
use toml_edit::{value, Array, DocumentMut, InlineTable, Item, Table, TableLike};

const SERVERS: &str = "mcp_servers";
const STDIO_FIELDS: &[&str] = &["command", "args", "cwd", "env", "env_vars"];
const HTTP_FIELDS: &[&str] = &[
    "url",
    "http_headers",
    "env_http_headers",
    "bearer_token",
    "bearer_token_env_var",
    "http_headers_helper",
    "auth",
    "oauth",
    "oauth_resource",
    "scopes",
];

fn parse_config(raw: &str) -> Result<DocumentMut, McpError> {
    raw.parse()
        .map_err(|_| McpError::format("invalid_config"))
}

fn server_table<'a>(doc: &'a DocumentMut, name: &str) -> Result<&'a dyn TableLike, McpError> {
    doc.get(SERVERS)
        .and_then(Item::as_table_like)
        .and_then(|servers| servers.get(name))
        .and_then(Item::as_table_like)
        .ok_or_else(missing_entry)
}

fn string_field(table: &dyn TableLike, field: &str) -> Result<String, McpError> {
    table.get(field).map_or_else(
        || Ok(String::new()),
        |item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| form_field_error(field))
        },
    )
}

fn key_values(table: &dyn TableLike, field: &str) -> Result<Vec<McpServerKeyValue>, McpError> {
    let Some(item) = table.get(field) else {
        return Ok(Vec::new());
    };
    item.as_table_like()
        .ok_or_else(|| form_field_error(field))?
        .iter()
        .map(|(key, item)| {
            let value = item.as_str().ok_or_else(|| form_field_error(field))?;
            Ok(McpServerKeyValue {
                key: key.to_owned(),
                value: value.to_owned(),
            })
        })
        .collect()
}

fn read_form(name: &str, table: &dyn TableLike) -> Result<McpServerInput, McpError> {
    let transport = match (table.contains_key("command"), table.contains_key("url")) {
        (true, false) => "stdio",
        (false, true) => "http",
        _ => return Err(form_field_error("command/url")),
    };
    let args = match table.get("args") {
        None => Vec::new(),
        Some(item) => item
            .as_array()
            .ok_or_else(|| form_field_error("args"))?
            .iter()
            .map(|arg| {
                arg.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| form_field_error("args"))
            })
            .collect::<Result<_, _>>()?,
    };
    Ok(McpServerInput {
        name: name.to_owned(),
        transport: transport.to_owned(),
        command: string_field(table, "command")?,
        cwd: string_field(table, "cwd")?,
        args,
        env: key_values(table, "env")?,
        url: string_field(table, "url")?,
        headers: key_values(table, "http_headers")?,
        enabled: table.get("enabled").and_then(Item::as_bool).unwrap_or(true),
    })
}

fn update_field(table: &mut dyn TableLike, field: &str, item: Option<Item>) {
    if let Some(item) = item {
        table.insert(field, item);
    } else {
        table.remove(field);
    }
}

fn string_item(string: &str) -> Option<Item> {
    (!string.is_empty()).then(|| value(string))
}

fn map_item(values: &[McpServerKeyValue]) -> Option<Item> {
    (!values.is_empty()).then(|| {
        let mut map = InlineTable::new();
        for pair in values {
            map.insert(&pair.key, toml_edit::Value::from(pair.value.as_str()));
        }
        value(map)
    })
}

fn apply_form(
    table: &mut dyn TableLike,
    input: &McpServerInput,
    previous: Option<&McpServerInput>,
) {
    let changed_transport = previous.is_some_and(|old| old.transport != input.transport);
    if changed_transport {
        let obsolete = if input.transport == "stdio" {
            HTTP_FIELDS
        } else {
            STDIO_FIELDS
        };
        for field in obsolete {
            table.remove(field);
        }
    }
    let previous = previous.filter(|_| !changed_transport);
    if input.transport == "stdio" {
        if previous.is_none_or(|old| old.command != input.command) {
            update_field(table, "command", string_item(&input.command));
        }
        if previous.is_none_or(|old| old.args != input.args) {
            update_field(
                table,
                "args",
                (!input.args.is_empty())
                    .then(|| value(input.args.iter().map(String::as_str).collect::<Array>())),
            );
        }
        if previous.is_none_or(|old| old.cwd != input.cwd) {
            update_field(table, "cwd", string_item(&input.cwd));
        }
        if previous.is_none_or(|old| old.env != input.env) {
            update_field(table, "env", map_item(&input.env));
        }
    } else {
        if previous.is_none_or(|old| old.url != input.url) {
            update_field(table, "url", string_item(&input.url));
        }
        if previous.is_none_or(|old| old.headers != input.headers) {
            update_field(table, "http_headers", map_item(&input.headers));
        }
    }
}

pub(super) fn read(raw: &str, name: &str) -> Result<McpServerInput, McpError> {
    read_form(name, server_table(&parse_config(raw)?, name)?)
}

pub(super) fn entry_version(raw: &str, name: &str) -> Result<String, McpError> {
    let doc = parse_config(raw)?;
    doc.get(SERVERS)
        .and_then(Item::as_table_like)
        .and_then(|servers| servers.get(name))
        .filter(|item| item.is_table_like())
        .map(crate::mcp::config::toml_entry_version)
        .ok_or_else(missing_entry)
}

pub(super) fn has_opposite_transport_fields(
    raw: &str,
    name: &str,
    transport: &str,
) -> Result<bool, McpError> {
    let doc = parse_config(raw)?;
    let Ok(table) = server_table(&doc, name) else {
        return Ok(false);
    };
    let fields = if transport == "stdio" { HTTP_FIELDS } else { STDIO_FIELDS };
    Ok(fields.iter().any(|field| table.contains_key(field)))
}

pub(super) fn create(
    raw: &str,
    name: &str,
    input: &McpServerInput,
) -> Result<String, McpError> {
    let mut doc = parse_config(raw)?;
    let servers = doc
        .as_table_mut()
        .entry(SERVERS)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| McpError::format("invalid_config"))?;
    if servers.contains_key(name) {
        return Err(super::duplicate_entry());
    }
    let mut table = Table::new();
    apply_form(&mut table, input, None);
    table.insert("enabled", value(input.enabled));
    servers.insert(name, Item::Table(table));
    Ok(doc.to_string())
}

pub(super) fn update(raw: &str, name: &str, input: &McpServerInput) -> Result<String, McpError> {
    let mut doc = parse_config(raw)?;
    let table = doc
        .get_mut(SERVERS)
        .and_then(Item::as_table_like_mut)
        .and_then(|servers| servers.get_mut(name))
        .and_then(Item::as_table_like_mut)
        .ok_or_else(missing_entry)?;
    let mut previous = read_form(name, table)?;
    previous.enabled = input.enabled;
    if &previous == input {
        return Ok(raw.to_owned());
    }
    apply_form(table, input, Some(&previous));
    Ok(doc.to_string())
}

pub(super) fn delete(raw: &str, name: &str) -> Result<String, McpError> {
    let mut doc = parse_config(raw)?;
    server_table(&doc, name)?;
    let servers = doc
        .get_mut(SERVERS)
        .and_then(Item::as_table_like_mut)
        .ok_or_else(missing_entry)?;
    servers.remove(name).ok_or_else(missing_entry)?;
    Ok(doc.to_string())
}
