use crate::mcp::McpError;
use serde_json::Value;
use std::iter::Peekable;
use std::str::Chars;

/// JSONC（opencode 的 `opencode.jsonc`）允许注释与尾逗号；写入会丢注释，
/// 所以这类文件只读。解析先做字符串感知的注释/尾逗号清理，再走 serde_json。
pub(super) fn parse_jsonc(text: &str, path: &str) -> Result<Value, McpError> {
    let stripped = strip_jsonc(text)
        .ok_or_else(|| McpError::format(format!("{path}: unterminated string in JSONC")))?;
    serde_json::from_str::<Value>(&stripped)
        .map_err(|error| McpError::format(format!("{path}: invalid JSON: {error}")))
}

fn copy_string(chars: &mut Peekable<Chars<'_>>, out: &mut String) -> Option<()> {
    out.push('"');
    while let Some(ch) = chars.next() {
        out.push(ch);
        match ch {
            '\\' => out.push(chars.next()?),
            '"' => return Some(()),
            _ => {}
        }
    }
    None
}

fn skip_block_comment(chars: &mut Peekable<Chars<'_>>) {
    chars.next();
    let mut previous = ' ';
    for next in chars.by_ref() {
        if previous == '*' && next == '/' {
            break;
        }
        previous = next;
    }
}

fn strip_jsonc(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut pending_comma = None;
    while let Some(ch) = chars.next() {
        match ch {
            '/' if chars.peek() == Some(&'/') => {
                if chars.by_ref().any(|next| next == '\n') {
                    out.push('\n');
                }
            }
            '/' if chars.peek() == Some(&'*') => skip_block_comment(&mut chars),
            // A comma is removable only outside strings. Never rescan string contents.
            '"' => {
                pending_comma = None;
                copy_string(&mut chars, &mut out)?;
            }
            ',' => {
                pending_comma = Some(out.len());
                out.push(ch);
            }
            ']' | '}' => {
                if let Some(index) = pending_comma.take() {
                    out.remove(index);
                }
                out.push(ch);
            }
            ch if ch.is_whitespace() => out.push(ch),
            _ => {
                pending_comma = None;
                out.push(ch);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests;
