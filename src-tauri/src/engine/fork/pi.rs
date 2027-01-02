//! Pi 会话分叉的单一快照定位、树完整性校验、活跃链导出与原生标题写入。
//!
//! 设计要点（逐条对应真实 Pi 1.8.0 / 1.12.0 验证结论）：
//! 1. **单一有上限快照**：一次读取源转录本（受 `MAX_FORK_SOURCE_BYTES` 保护），
//!    基于同一份字节快照完成头身份核对（`id` + `cwd`）、定位、完整性校验与
//!    分支内容构建，彻底消除定位与复制之间的文件变更竞态（追加、截短、调包）。
//! 2. **精确锚定所选回答**：优先使用前端传入的 `assistant_entry_id`（并核对
//!    `user_entry_id` 在其祖先链上）；无 ID 兜底时按归一化文本 + `same_text_count`
//!    + `assistant_text_sha256` 定位该轮助手回答，无法确认时明确报错提示刷新重试。
//!    分叉严格止于所选回答，不带入回答后的 `bashExecution` 或并列 `branch_summary`。
//! 3. **树完整性硬校验**：v2/v3 会话强制校验条目 ID 唯一、回溯 `parentId` 无环无断链
//!    且完整回到根、所选回答位于保留路径上、保留路径内所有 `toolCall` 与 `toolResult`
//!    完整配对且选定轮次非未完成中断状态；任何不满足均报错且不写文件不登记。
//! 4. **与 Pi 原生格式完全兼容**：
//!    - 重写后的 `type == "session"` 永远作为首条有效记录（剥离旧前置 `title` 行）；
//!    - 参照 Pi `SessionManager.createBranchedSession` 结算全文件当前有效书签
//!      `labelsById`，剥离沿途 `label` 并重连 `parentId`（同步修正 `compaction.firstKeptEntryId`），
//!      最后仅追加当前仍有效的书签，避免已清除的旧书签复活；
//!    - 保留保留路径上的 `context_edit`（含紧随所选回答之后针对保留节点的 `context_edit`），
//!      并在末尾追加挂在当前 `leafId` 下的 `session_info` 写入分支标题。

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

use super::*;

/// 提取一条 JSON 记录的树节点 id（仅非 `session` 头且 `id` 非空才算树条目）。
fn tree_entry_id(value: &serde_json::Value) -> Option<&str> {
    if value.get("type").and_then(serde_json::Value::as_str) == Some("session") {
        return None;
    }
    value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
}

fn tree_entry_parent_id(value: &serde_json::Value) -> Option<&str> {
    value
        .get("parentId")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
}

fn trim_line_ending(buffer: &mut Vec<u8>) {
    if buffer.last() == Some(&b'\n') {
        buffer.pop();
        if buffer.last() == Some(&b'\r') {
            buffer.pop();
        }
    }
}

/// Pi 源会话 id 校验，与 Pi CLI `assertValidSessionId` 完全同口径：
/// 首尾为 ASCII 字母或数字，中间允许字母/数字/`.`/`_`/`-`。
///
/// 这里**刻意不拒绝** `.jsonl` / `.JSONL` 后缀：Pi 的 `--session-id` 明确接受
/// `custom.jsonl` / `custom.JSONL`，源 ID 语法校验应与 `--session` 的路径解析分开。
/// 分支自身的新 ID 恒为裸 UUIDv4，不会触发 `--session` 的 `.jsonl` 路径分支。
pub(crate) fn pi_source_id_ok(value: &str) -> bool {
    let bytes = value.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    let last = rest.last().copied().unwrap_or(first);
    first.is_ascii_alphanumeric()
        && last.is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// 核对 Pi 会话头中的 `cwd` 与登记的 `workspace_path` 是否指向同一目录。
fn pi_cwd_matches(header_cwd: &str, workspace_path: &str) -> bool {
    let left = header_cwd.trim();
    let right = workspace_path.trim();
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left == right {
        return true;
    }
    if let (Ok(a), Ok(b)) = (
        dunce::canonicalize(Path::new(left)),
        dunce::canonicalize(Path::new(right)),
    ) {
        return a == b;
    }
    normalize_path_spelling(left) == normalize_path_spelling(right)
}

fn normalize_path_spelling(raw: &str) -> String {
    let replaced = raw
        .strip_prefix(r"\\?\")
        .unwrap_or(raw)
        .replace('\\', "/");
    let trimmed = if replaced.len() > 1 {
        replaced.trim_end_matches('/')
    } else {
        replaced.as_str()
    };
    // 兼容 Windows 盘符大小写（如 `C:/repo` vs `c:/repo`）。
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let mut out = String::with_capacity(trimmed.len());
        out.push((bytes[0] as char).to_ascii_lowercase());
        out.push_str(&trimmed[1..]);
        out
    } else {
        trimmed.to_string()
    }
}

/// Pi 分支的落盘路径：与源文件同目录，命名为 `<UTC 时间戳>_<新id>.jsonl`，与 Pi
/// 原生 `SessionManager.createBranchedSession`（`toISOString().replace(/[:.]/g, "-")`）
/// 保持一致。
pub(super) fn pi_branch_path<Tz: chrono::TimeZone>(
    source_path: &Path,
    target_session_id: &str,
    now: chrono::DateTime<Tz>,
) -> Result<PathBuf, String> {
    let utc = now.with_timezone(&chrono::Utc);
    let file_ts = utc.format("%Y-%m-%dT%H-%M-%S-%3fZ");
    Ok(source_dir(source_path)?.join(format!("{file_ts}_{target_session_id}.jsonl")))
}

/// Pi 的身份改写：改写 `type == "session"` 头部行的 `id` / `timestamp` / `parentSession`，
/// 保留 `cwd`、`version` 等其余字段不变。
pub(super) fn pi_rewrite_identity(
    value: &mut serde_json::Value,
    target_session_id: &str,
    timestamp: &str,
    source_path: &Path,
) -> bool {
    let Some(object) = value.as_object_mut() else {
        return false;
    };
    if object.get("type").and_then(serde_json::Value::as_str) != Some("session") {
        return false;
    }
    object.insert(
        "id".to_string(),
        serde_json::Value::String(target_session_id.to_string()),
    );
    object.insert(
        "timestamp".to_string(),
        serde_json::Value::String(timestamp.to_string()),
    );
    object.insert(
        "parentSession".to_string(),
        serde_json::Value::String(source_path.to_string_lossy().into_owned()),
    );
    true
}

/// 单次受限读取源文件进内存快照（不超过 `MAX_FORK_SOURCE_BYTES`）。
fn read_pi_snapshot_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("读取源会话失败({}): {e}", path.display()))?;
    let mut snapshot = Vec::new();
    file.take(MAX_FORK_SOURCE_BYTES + 1)
        .read_to_end(&mut snapshot)
        .map_err(|e| format!("读取源会话失败({}): {e}", path.display()))?;
    if snapshot.len() as u64 > MAX_FORK_SOURCE_BYTES {
        return Err(format!(
            "源会话转录本超过 {} MiB 上限，已拒绝分叉",
            MAX_FORK_SOURCE_BYTES / (1024 * 1024),
        ));
    }
    Ok(snapshot)
}

#[derive(Clone)]
struct PiEntry {
    source_line: usize,
    value: serde_json::Value,
    id: Option<String>,
    parent_id: Option<String>,
    kind: String,
    role: Option<String>,
}

struct PiSnapshot {
    header: serde_json::Value,
    is_tree_format: bool,
    entries: Vec<PiEntry>,
    by_id: HashMap<String, usize>,
    /// 全文件结算后的当前有效书签：`targetId -> (label, timestamp)`。
    /// 与 Pi `SessionManager._buildIndex` 同口径：空或缺失 `label` 会清除旧书签。
    labels_by_id: HashMap<String, (String, String)>,
    /// 全文件原始有效行总数（供 v1 回退与校验使用）。
    all_raw_lines: Vec<(usize, Vec<u8>)>,
}

impl PiSnapshot {
    fn parse(
        snapshot: &[u8],
        source_path: &Path,
        expected_identity: Option<(&str, &str)>,
    ) -> Result<Self, String> {
        let mut cursor = std::io::Cursor::new(snapshot);
        let mut buffer = Vec::new();
        let mut header: Option<serde_json::Value> = None;
        let mut header_version: u64 = 1;
        let mut entries: Vec<PiEntry> = Vec::new();
        let mut by_id: HashMap<String, usize> = HashMap::new();
        let mut labels_by_id: HashMap<String, (String, String)> = HashMap::new();
        let mut all_raw_lines: Vec<(usize, Vec<u8>)> = Vec::new();
        let mut any_entry_has_id = false;
        let mut missing_id_after_header = false;

        for source_line in 0usize.. {
            buffer.clear();
            let read = cursor
                .read_until(b'\n', &mut buffer)
                .map_err(|e| format!("读取源转录本失败: {e}"))?;
            if read == 0 {
                break;
            }
            trim_line_ending(&mut buffer);
            if buffer.iter().all(|byte| byte.is_ascii_whitespace()) {
                continue;
            }
            all_raw_lines.push((source_line, buffer.clone()));

            let Ok(text) = std::str::from_utf8(&buffer) else {
                continue;
            };
            let Some(value) = parse_json_line(text.trim_start_matches('\u{feff}')) else {
                continue;
            };
            let kind = value
                .get("type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();

            if header.is_none() {
                if kind == "session" {
                    header_version = value
                        .get("version")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(1);
                    header = Some(value);
                    continue;
                }
                // 兼容老文件里排在 `session` 头前面的 `title` 行：记录跳过，
                // 导出分支时不会再放在 `session` 头前面（两版 Pi 都会拒收）。
                if kind == "title" {
                    continue;
                }
                return Err(format!(
                    "源转录本首条有效记录不是 Pi 会话头（type=session）: {}",
                    source_path.display()
                ));
            }

            if kind == "session" {
                continue;
            }

            let id = tree_entry_id(&value).map(str::to_string);
            let parent_id = tree_entry_parent_id(&value).map(str::to_string);
            if let Some(entry_id) = &id {
                any_entry_has_id = true;
                if by_id.contains_key(entry_id) {
                    return Err(format!(
                        "源转录本存在重复记录 ID（{entry_id}），无法安全分叉"
                    ));
                }
                by_id.insert(entry_id.clone(), entries.len());
            } else {
                missing_id_after_header = true;
            }

            if kind == "label" {
                if let Some(target_id) = value
                    .get("targetId")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let label = value
                        .get("label")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(label) = label {
                        let ts = value
                            .get("timestamp")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        labels_by_id.insert(target_id.to_string(), (label.to_string(), ts));
                    } else {
                        labels_by_id.remove(target_id);
                    }
                }
            }

            let role = if kind == "message" {
                value
                    .get("message")
                    .and_then(|m| m.get("role"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            } else {
                None
            };

            entries.push(PiEntry {
                source_line,
                value,
                id,
                parent_id,
                kind,
                role,
            });
        }

        let header = header.ok_or_else(|| {
            format!("源转录本缺少 Pi 会话头（type=session）: {}", source_path.display())
        })?;
        let header_id = header
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("源转录本 Pi 会话头缺少 id: {}", source_path.display()))?;
        let header_cwd = header
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("源转录本 Pi 会话头缺少 cwd: {}", source_path.display()))?;

        if let Some((expected_id, expected_ws)) = expected_identity {
            if header_id != expected_id {
                return Err(format!(
                    "源会话文件身份与登记记录不一致（期望 ID {expected_id}，实际 {header_id}），请刷新后重试"
                ));
            }
            if !pi_cwd_matches(header_cwd, expected_ws) {
                return Err(format!(
                    "源会话文件工作目录与登记记录不一致（期望 {expected_ws}，实际 {header_cwd}），请刷新后重试"
                ));
            }
        }

        let is_tree_format = header_version >= 2 || any_entry_has_id;
        if is_tree_format && missing_id_after_header {
            return Err("源转录本包含缺少 ID 的损坏记录，无法安全分叉".into());
        }

        Ok(Self {
            header,
            is_tree_format,
            entries,
            by_id,
            labels_by_id,
            all_raw_lines,
        })
    }

    /// 回溯 `start_idx` 到根的完整路径；遇到环、断链或未回到根均明确报错。
    fn walk_to_root(&self, start_idx: usize) -> Result<Vec<usize>, String> {
        let mut path = Vec::new();
        let mut visited: HashSet<&str> = HashSet::new();
        let mut current = Some(start_idx);
        while let Some(idx) = current {
            let entry = &self.entries[idx];
            let id = entry
                .id
                .as_deref()
                .ok_or_else(|| "源转录本包含缺少 ID 的损坏记录，无法安全分叉".to_string())?;
            if !visited.insert(id) {
                return Err(format!(
                    "源转录本存在循环引用（parentId 环，涉及记录 {id}），无法安全分叉"
                ));
            }
            path.push(idx);
            match entry.parent_id.as_deref() {
                None => break,
                Some(parent_id) => {
                    let Some(&parent_idx) = self.by_id.get(parent_id) else {
                        return Err(format!(
                            "源转录本存在断链（找不到 parentId: {parent_id}），无法安全分叉"
                        ));
                    };
                    current = Some(parent_idx);
                }
            }
        }
        path.reverse();
        Ok(path)
    }

    /// 校验保留路径上是否存在未配对的 `toolCall` / 未完成的所选轮次。
    fn validate_path_integrity(
        &self,
        path: &[usize],
        target_idx: usize,
    ) -> Result<(), String> {
        if path.last() != Some(&target_idx) {
            return Err("所选回答不在保留路径上，无法分叉".into());
        }
        let mut open_tool_calls: HashSet<String> = HashSet::new();
        let mut unnamed_open_calls = 0usize;
        let mut saw_any_message = false;

        for &idx in path {
            let entry = &self.entries[idx];
            if entry.kind != "message" {
                continue;
            }
            let Some(message) = entry.value.get("message") else {
                continue;
            };
            match entry.role.as_deref() {
                Some("user") => saw_any_message = true,
                Some("assistant") => {
                    saw_any_message = true;
                    if let Some(parts) = message.get("content").and_then(serde_json::Value::as_array)
                    {
                        for part in parts {
                            if part.get("type").and_then(serde_json::Value::as_str)
                                == Some("toolCall")
                            {
                                if let Some(call_id) = part
                                    .get("id")
                                    .and_then(serde_json::Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    open_tool_calls.insert(call_id.to_string());
                                } else {
                                    unnamed_open_calls += 1;
                                }
                            }
                        }
                    }
                }
                Some("toolResult") => {
                    if let Some(call_id) = message
                        .get("toolCallId")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        open_tool_calls.remove(call_id);
                    } else if unnamed_open_calls > 0 {
                        unnamed_open_calls -= 1;
                    }
                }
                _ => {}
            }
        }

        if !saw_any_message {
            return Err("源会话没有可分叉的对话消息".into());
        }
        if !open_tool_calls.is_empty() || unnamed_open_calls > 0 {
            return Err("所选轮次包含未完成的工具调用（缺少工具结果），无法分叉".into());
        }

        let target = &self.entries[target_idx];
        if target.kind == "message" && target.role.as_deref() == Some("assistant") {
            let stop_reason = target
                .value
                .get("message")
                .and_then(|m| m.get("stopReason"))
                .and_then(serde_json::Value::as_str);
            if stop_reason == Some("toolUse") {
                return Err("所选轮次仍在等待工具执行结果，尚未完成，无法分叉".into());
            }
        }
        Ok(())
    }
}

/// 已就绪的 Pi 分支落盘数据（基于单次内存快照构造，写出时不再二次读取源文件）。
pub(super) struct PreparedPiFork {
    pub plan: ForkPlan,
    source_path: PathBuf,
    header: serde_json::Value,
    retained_entries: Vec<serde_json::Value>,
    /// 保留条目中用于保持原样字节的 v1 原始行（仅 v1 无 id 老格式使用）。
    legacy_v1_lines: Option<Vec<Vec<u8>>>,
    leaf_id: Option<String>,
    existing_ids: HashSet<String>,
    is_tree_format: bool,
}

impl PreparedPiFork {
    /// 一次性原子写出分支文件（`session` 为第 0 行 + 活跃链 + 有效书签 + 末尾 `session_info` 标题），
    /// 并返回完整的 `ForkPlan` 与实际落盘路径。
    pub(super) fn write_with_title(mut self, branch_title: &str) -> Result<(ForkPlan, PathBuf), String> {
        let now = chrono::Utc::now();
        let dest = pi_branch_path(&self.source_path, &self.plan.target_session_id, now)?;
        if dest.exists() {
            return Err(format!("分支转录本路径已被占用: {}", dest.display()));
        }
        let timestamp = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        if !pi_rewrite_identity(
            &mut self.header,
            &self.plan.target_session_id,
            &timestamp,
            &self.source_path,
        ) {
            return Err(format!(
                "源转录本缺少 Pi 会话头（type=session）: {}",
                self.source_path.display()
            ));
        }

        let header_line = serde_json::to_string(&self.header)
            .map_err(|e| format!("序列化 Pi 会话头失败: {e}"))?;

        let sanitized_title = sanitize_session_info_name(branch_title);
        let session_info_line = if !sanitized_title.is_empty() && self.is_tree_format {
            let entry_id = generate_pi_entry_id(&self.existing_ids);
            let record = serde_json::json!({
                "type": "session_info",
                "id": entry_id,
                "parentId": self.leaf_id,
                "timestamp": timestamp,
                "name": sanitized_title,
            });
            Some(
                serde_json::to_string(&record)
                    .map_err(|e| format!("序列化 Pi 标题记录失败: {e}"))?,
            )
        } else {
            None
        };

        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|e| format!("创建分支转录本失败: {e}"))?;

        let write_result = (|| -> Result<(), String> {
            out.write_all(header_line.as_bytes())
                .and_then(|_| out.write_all(b"\n"))
                .map_err(|e| format!("写入分支转录本失败: {e}"))?;

            if let Some(legacy_lines) = &self.legacy_v1_lines {
                for raw in legacy_lines {
                    out.write_all(raw)
                        .and_then(|_| out.write_all(b"\n"))
                        .map_err(|e| format!("写入分支转录本失败: {e}"))?;
                }
            } else {
                for entry in &self.retained_entries {
                    let line = serde_json::to_string(entry)
                        .map_err(|e| format!("序列化分支记录失败: {e}"))?;
                    out.write_all(line.as_bytes())
                        .and_then(|_| out.write_all(b"\n"))
                        .map_err(|e| format!("写入分支转录本失败: {e}"))?;
                }
            }

            if let Some(info) = &session_info_line {
                out.write_all(info.as_bytes())
                    .and_then(|_| out.write_all(b"\n"))
                    .map_err(|e| format!("写入 Pi 标题记录失败: {e}"))?;
            }
            out.flush().map_err(|e| format!("刷新分支转录本失败: {e}"))
        })();

        if let Err(error) = write_result {
            drop(out);
            let _ = std::fs::remove_file(&dest);
            return Err(error);
        }
        Ok((self.plan, dest))
    }
}

fn sanitize_session_info_name(title: &str) -> String {
    title
        .split(['\r', '\n'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

/// 检查一条助手条目（原始文本或经 `context_edit` 投影后的解析文本）是否匹配期望的 SHA-256。
fn assistant_entry_matches_sha256(
    entry: &PiEntry,
    parsed_messages: &[crate::history::Message],
    expected_sha256_lower: &str,
) -> bool {
    if let Some(entry_id) = entry.id.as_deref() {
        let mut matched_any = false;
        for m in parsed_messages
            .iter()
            .filter(|m| m.role == "assistant" && m.entry_id.as_deref() == Some(entry_id))
        {
            matched_any = true;
            if text_sha256_hex(&m.text) == expected_sha256_lower
                || text_sha256_hex(m.text.trim()) == expected_sha256_lower
            {
                return true;
            }
        }
        if matched_any {
            // 若该条目在 `parsed_messages` 里已经被 `context_edit` 改写，只有改写后
            // 文本匹配（上面已检）或原文匹配才算合法。
        }
    }
    let raw_text = assistant_raw_text(&entry.value);
    !raw_text.is_empty()
        && (text_sha256_hex(&raw_text) == expected_sha256_lower
            || text_sha256_hex(raw_text.trim()) == expected_sha256_lower)
}

fn assistant_raw_text(value: &serde_json::Value) -> String {
    let Some(content) = value.get("message").and_then(|m| m.get("content")) else {
        return String::new();
    };
    match content {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter(|p| p.get("type").and_then(serde_json::Value::as_str) == Some("text"))
            .filter_map(|p| p.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 基于单次内存快照完成 Pi 分叉的解析、核对、定位、完整性校验与分支内容准备。
pub(super) fn prepare_pi_fork(
    db: &crate::db::Db,
    session_id: &str,
    at: Option<&ForkAnchor>,
) -> Result<PreparedPiFork, String> {
    if !pi_source_id_ok(session_id) {
        return Err(format!("会话 id 格式不合法: {session_id}"));
    }
    if let Some(anchor) = at {
        if !is_valid_sha256_hex(&anchor.user_text_sha256) {
            return Err("分叉点锚点不是合法的 SHA-256".into());
        }
        if let Some(hash) = anchor.assistant_text_sha256.as_deref() {
            if !is_valid_sha256_hex(hash) {
                return Err("所选回答摘要不是合法的 SHA-256".into());
            }
        }
    }

    let source = crate::history::reader::session_meta_by_id(db, "pi", session_id)?
        .ok_or_else(|| format!("session not found: pi/{session_id}"))?;
    let source_path = PathBuf::from(&source.file_path);
    let snapshot_bytes = read_pi_snapshot_bounded(&source_path)?;
    let (accepted, _) = db.accepted_internal_frames("pi", session_id)?;

    prepare_pi_fork_from_snapshot(
        &snapshot_bytes,
        &source_path,
        session_id,
        &source.workspace_path,
        source
            .custom_title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(source.title),
        at,
        &accepted,
    )
}

/// 纯内存快照分叉核心（无 DB 依赖，便于直接对同一份快照做边界测试与竞态回归）。
pub(super) fn prepare_pi_fork_from_snapshot(
    snapshot_bytes: &[u8],
    source_path: &Path,
    source_session_id: &str,
    workspace_path: &str,
    source_title: String,
    at: Option<&ForkAnchor>,
    accepted_frames: &HashSet<String>,
) -> Result<PreparedPiFork, String> {
    let snap = PiSnapshot::parse(
        snapshot_bytes,
        source_path,
        Some((source_session_id, workspace_path)),
    )?;
    if snap.entries.is_empty() {
        return Err("源会话没有可分叉的对话消息".into());
    }

    let parsed = crate::history::parse_pi_bytes(snapshot_bytes, accepted_frames)?;
    let target_session_id = new_bare_uuid();

    // 1. 定位目标条目（v2/v3 树状优先按 assistant_entry_id；v1 按所选轮最后一条 assistant）
    let target_idx = locate_pi_target_entry(&snap, snapshot_bytes, &parsed.messages, at, accepted_frames)?;

    // 2. 构建并校验保留路径
    if !snap.is_tree_format {
        // v1 老格式（无 id/parentId）：保留 `[0..=target_idx]` 内的有效条目（不含前置 title）
        let path: Vec<usize> = (0..=target_idx).collect();
        snap.validate_path_integrity(&path, target_idx)?;
        let target_line = snap.entries[target_idx].source_line;
        let legacy_lines: Vec<Vec<u8>> = snap
            .all_raw_lines
            .iter()
            .filter(|(line_no, raw)| {
                if *line_no > target_line {
                    return false;
                }
                if let Ok(text) = std::str::from_utf8(raw) {
                    if let Some(val) = parse_json_line(text.trim_start_matches('\u{feff}')) {
                        let kind = val.get("type").and_then(serde_json::Value::as_str);
                        if matches!(kind, Some("session") | Some("title")) {
                            return false;
                        }
                    }
                }
                true
            })
            .map(|(_, raw)| raw.clone())
            .collect();
        let has_later_substantive = snap.entries[target_idx + 1..]
            .iter()
            .any(is_substantive_entry);
        let at_tip = at.is_none() || !has_later_substantive;
        let keep_records = (!at_tip).then_some(target_line + 1);
        return Ok(PreparedPiFork {
            plan: ForkPlan {
                source_session_id: source_session_id.to_string(),
                source_engine: "pi".to_string(),
                workspace_path: workspace_path.to_string(),
                target_session_id,
                at_tip,
                keep_records,
                source_title,
                degraded: Vec::new(),
            },
            source_path: source_path.to_path_buf(),
            header: snap.header,
            retained_entries: Vec::new(),
            legacy_v1_lines: Some(legacy_lines),
            leaf_id: None,
            existing_ids: HashSet::new(),
            is_tree_format: false,
        });
    }

    // v2/v3 树状格式：严格回溯到根（拒绝环路与断链）+ 工具配对校验
    let raw_path = snap.walk_to_root(target_idx)?;
    snap.validate_path_integrity(&raw_path, target_idx)?;

    // 3. 参照 Pi `SessionManager.createBranchedSession` 剥离沿途 `label` 并重连 `parentId`
    //    （同步修正 `compaction.firstKeptEntryId`），随后再按当前有效 `labels_by_id` 重建书签。
    let mut retained: Vec<serde_json::Value> = Vec::with_capacity(raw_path.len() + 4);
    let mut replacement_by_label_id: HashMap<String, String> = HashMap::new();
    let mut pending_label_ids: Vec<String> = Vec::new();
    let mut path_parent_id: Option<String> = None;
    let mut kept_ids: HashSet<String> = HashSet::new();
    let mut kept_order: Vec<String> = Vec::new();

    for &idx in &raw_path {
        let entry = &snap.entries[idx];
        let entry_id = entry
            .id
            .as_deref()
            .ok_or_else(|| "源转录本包含缺少 ID 的损坏记录，无法安全分叉".to_string())?;
        if entry.kind == "label" {
            pending_label_ids.push(entry_id.to_string());
            continue;
        }
        for label_id in pending_label_ids.drain(..) {
            replacement_by_label_id.insert(label_id, entry_id.to_string());
        }
        let mut cloned = entry.value.clone();
        if let Some(obj) = cloned.as_object_mut() {
            obj.insert(
                "parentId".to_string(),
                match &path_parent_id {
                    Some(p) => serde_json::Value::String(p.clone()),
                    None => serde_json::Value::Null,
                },
            );
            if entry.kind == "compaction" {
                if let Some(first_kept) = obj
                    .get("firstKeptEntryId")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
                {
                    if first_kept != entry_id {
                        if let Some(mapped) = replacement_by_label_id.get(&first_kept) {
                            obj.insert(
                                "firstKeptEntryId".to_string(),
                                serde_json::Value::String(mapped.clone()),
                            );
                        }
                    }
                }
            }
        }
        path_parent_id = Some(entry_id.to_string());
        kept_ids.insert(entry_id.to_string());
        kept_order.push(entry_id.to_string());
        retained.push(cloned);
    }

    // 4. 保留当前活跃链上在目标之后、但仍作用于 `kept_ids` 内条目的 `context_edit`
    //    （既覆盖紧随所选回答之后的 `context_edit`，也覆盖后续轮次回过头对前文做的
    //    `context_edit`，保证源会话界面、分支界面与 Pi 恢复三者一致；同时绝不吸纳
    //    死分支上的编辑、也不引入 `bashExecution` / `branch_summary`）。
    let target_entry_id = snap.entries[target_idx].id.as_deref().unwrap_or_default();
    let active_tail_path = snap
        .entries
        .len()
        .checked_sub(1)
        .and_then(|last| snap.walk_to_root(last).ok());
    let mut extra_context_edits: Vec<usize> = Vec::new();
    if let Some(active_path) = active_tail_path {
        if let Some(pos) = active_path.iter().position(|&i| i == target_idx) {
            for &idx in &active_path[pos + 1..] {
                let entry = &snap.entries[idx];
                if entry.kind != "context_edit" {
                    continue;
                }
                let Some(id) = entry.id.as_deref() else {
                    continue;
                };
                if kept_ids.contains(id) {
                    continue;
                }
                let targets_kept = entry
                    .value
                    .get("targetId")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|t| kept_ids.contains(t));
                if targets_kept {
                    extra_context_edits.push(idx);
                }
            }
        }
    }
    if extra_context_edits.is_empty() {
        // 如果目标本身位于历史旁支而非当前活跃叶子的祖先链，兜底只检查紧随目标后的元信息链。
        let mut meta_chain_ids: HashSet<String> = HashSet::new();
        meta_chain_ids.insert(target_entry_id.to_string());
        for (idx, entry) in snap.entries.iter().enumerate().skip(target_idx + 1) {
            let Some(id) = entry.id.as_deref() else {
                continue;
            };
            let Some(parent) = entry.parent_id.as_deref() else {
                continue;
            };
            if !meta_chain_ids.contains(parent) {
                continue;
            }
            if matches!(entry.kind.as_str(), "context_edit" | "label" | "session_info") {
                meta_chain_ids.insert(id.to_string());
                if entry.kind == "context_edit"
                    && !kept_ids.contains(id)
                    && entry
                        .value
                        .get("targetId")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|t| kept_ids.contains(t))
                {
                    extra_context_edits.push(idx);
                }
            }
        }
    }
    for idx in extra_context_edits {
        let entry = &snap.entries[idx];
        let Some(id) = entry.id.as_deref() else {
            continue;
        };
        let mut cloned = entry.value.clone();
        if let Some(obj) = cloned.as_object_mut() {
            obj.insert(
                "parentId".to_string(),
                match &path_parent_id {
                    Some(p) => serde_json::Value::String(p.clone()),
                    None => serde_json::Value::Null,
                },
            );
        }
        path_parent_id = Some(id.to_string());
        kept_ids.insert(id.to_string());
        retained.push(cloned);
    }

    // 5. 仅按 Pi 当前有效书签状态重建书签（已清除的旧书签不会复活）。
    let mut existing_ids = kept_ids.clone();
    for target_id in &kept_order {
        if let Some((label, label_ts)) = snap.labels_by_id.get(target_id) {
            let new_label_id = generate_pi_entry_id(&existing_ids);
            existing_ids.insert(new_label_id.clone());
            let ts = if label_ts.is_empty() {
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            } else {
                label_ts.clone()
            };
            retained.push(serde_json::json!({
                "type": "label",
                "id": new_label_id,
                "parentId": path_parent_id,
                "timestamp": ts,
                "targetId": target_id,
                "label": label,
            }));
            path_parent_id = Some(new_label_id);
        }
    }

    let has_later_substantive = snap.entries[target_idx + 1..]
        .iter()
        .any(is_substantive_entry);
    let at_tip = at.is_none() || !has_later_substantive;
    let keep_records = (!at_tip).then_some(snap.entries[target_idx].source_line + 1);

    Ok(PreparedPiFork {
        plan: ForkPlan {
            source_session_id: source_session_id.to_string(),
            source_engine: "pi".to_string(),
            workspace_path: workspace_path.to_string(),
            target_session_id,
            at_tip,
            keep_records,
            source_title,
            degraded: Vec::new(),
        },
        source_path: source_path.to_path_buf(),
        header: snap.header,
        retained_entries: retained,
        legacy_v1_lines: None,
        leaf_id: path_parent_id,
        existing_ids,
        is_tree_format: true,
    })
}

fn is_substantive_entry(entry: &PiEntry) -> bool {
    !matches!(
        entry.kind.as_str(),
        "session_info" | "label" | "context_edit"
    )
}

fn locate_pi_target_entry(
    snap: &PiSnapshot,
    snapshot_bytes: &[u8],
    parsed_messages: &[crate::history::Message],
    at: Option<&ForkAnchor>,
    accepted_frames: &HashSet<String>,
) -> Result<usize, String> {
    let Some(anchor) = at else {
        // tip 分叉：取活跃链上最后一条对话消息（跳过元数据与界面不可见的独立 bashExecution）；
        // 若末尾是未回答的 user 或缺少最终回答的 toolResult，则明确拒绝。
        let last_msg = if snap.is_tree_format {
            let last_idx = snap
                .entries
                .len()
                .checked_sub(1)
                .ok_or_else(|| "源会话没有可分叉的对话消息".to_string())?;
            let path = snap.walk_to_root(last_idx)?;
            path.iter()
                .rev()
                .copied()
                .find(|&idx| {
                    let e = &snap.entries[idx];
                    e.kind == "message" && e.role.as_deref() != Some("bashExecution")
                })
        } else {
            snap.entries.iter().rposition(|e| {
                e.kind == "message" && e.role.as_deref() != Some("bashExecution")
            })
        };
        let target = last_msg.ok_or_else(|| "源会话没有可分叉的对话消息".to_string())?;
        match snap.entries[target].role.as_deref() {
            Some("user") => {
                return Err("源会话最后一轮尚未完成（缺少助手回答），无法分叉".into());
            }
            Some("toolResult") => {
                return Err("源会话最后一轮工具调用后尚未生成最终回答，无法分叉".into());
            }
            _ => return Ok(target),
        }
    };

    // 1. 首选：直接按被点击的助手记录 ID 定位（不受重复提问、/tree 分支、独立 bashExecution 干扰）。
    if let Some(assistant_id) = anchor
        .assistant_entry_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        if !snap.is_tree_format {
            return Err("源会话格式不包含记录 ID，请刷新会话后重试".into());
        }
        let Some(&assistant_idx) = snap.by_id.get(assistant_id) else {
            return Err("未能在源会话中定位所选回答（记录可能已变化），请刷新会话后重试".into());
        };
        let entry = &snap.entries[assistant_idx];
        if entry.kind != "message" || entry.role.as_deref() != Some("assistant") {
            return Err("所选记录不是有效的助手回答，无法分叉".into());
        }
        let path = snap.walk_to_root(assistant_idx)?;
        if let Some(user_id) = anchor
            .user_entry_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            let has_user = path.iter().any(|&idx| {
                snap.entries[idx].id.as_deref() == Some(user_id)
                    && snap.entries[idx].kind == "message"
                    && snap.entries[idx].role.as_deref() == Some("user")
            });
            if !has_user {
                return Err("所选回答与提问轮次不匹配，请刷新会话后重试".into());
            }
        }
        if let Some(expected_hash) = anchor.assistant_text_sha256.as_deref() {
            let expected = expected_hash.to_ascii_lowercase();
            if !assistant_entry_matches_sha256(entry, parsed_messages, &expected) {
                return Err("所选回答内容已发生变化，请刷新会话后重试".into());
            }
        }
        return Ok(assistant_idx);
    }

    // 2. 兜底（无 assistant_entry_id，如当场流式未重载或旧客户端）：
    //    先校验界面同文本计数与磁盘是否同步，再精确定位该轮 user 对应的助手回答。
    let user_ordinal = locate_user_ordinal_strict(parsed_messages, anchor)?;
    let user_lines = crate::history::user_row_lines(
        "pi",
        std::io::Cursor::new(snapshot_bytes),
        accepted_frames,
    );
    let anchor_line = *user_lines
        .get(user_ordinal)
        .ok_or_else(|| "未能在源会话中定位该轮提问，请刷新会话后重试".to_string())?;
    if anchor_line == usize::MAX {
        return Err("未能在源会话中定位该轮提问，请刷新会话后重试".into());
    }
    let next_user_line = *user_lines.get(user_ordinal + 1).unwrap_or(&usize::MAX);

    let user_entry_idx = snap
        .entries
        .iter()
        .position(|e| e.source_line == anchor_line)
        .ok_or_else(|| "未能在源会话中定位该轮提问记录，请刷新会话后重试".to_string())?;

    // 在 `[user_entry_idx + 1 .. next_user_line)` 中筛选属于该轮的助手回答条目
    // （v2/v3 要求位于该 user 条目的子树内，绝不跨分支、也绝不选 branch_summary / bashExecution）。
    let mut subtree_ids: HashSet<String> = HashSet::new();
    if let Some(uid) = snap.entries[user_entry_idx].id.as_deref() {
        subtree_ids.insert(uid.to_string());
    }
    let mut candidate_assistants: Vec<usize> = Vec::new();
    for (idx, entry) in snap.entries.iter().enumerate().skip(user_entry_idx + 1) {
        if entry.source_line >= next_user_line {
            break;
        }
        if snap.is_tree_format {
            let in_subtree = entry
                .parent_id
                .as_deref()
                .is_some_and(|p| subtree_ids.contains(p));
            if !in_subtree {
                continue;
            }
            if let Some(id) = entry.id.as_deref() {
                subtree_ids.insert(id.to_string());
            }
        }
        if entry.kind == "message" && entry.role.as_deref() == Some("assistant") {
            candidate_assistants.push(idx);
        }
    }

    if candidate_assistants.is_empty() {
        return Err("所选轮次尚未完成（缺少助手回答），无法分叉".into());
    }

    if let Some(expected_hash) = anchor.assistant_text_sha256.as_deref() {
        let expected = expected_hash.to_ascii_lowercase();
        if let Some(&matched) = candidate_assistants.iter().rev().find(|&&idx| {
            assistant_entry_matches_sha256(&snap.entries[idx], parsed_messages, &expected)
        }) {
            return Ok(matched);
        }
        return Err("未能在源会话中确认所选回答，请刷新会话后重试".into());
    }

    Ok(*candidate_assistants.last().expect("非空"))
}

fn locate_user_ordinal_strict(
    parsed: &[crate::history::Message],
    anchor: &ForkAnchor,
) -> Result<usize, String> {
    if anchor.user_entry_id.is_none() {
        if let Some(expected) = anchor.same_text_count {
            let wanted = anchor.user_text_sha256.to_ascii_lowercase();
            let count = parsed
                .iter()
                .filter(|m| {
                    m.role == "user"
                        && (text_sha256_hex(m.text.trim()) == wanted
                            || text_sha256_hex(&m.text) == wanted)
                })
                .count();
            if count < expected as usize {
                return Err(
                    "界面与磁盘记录不同步，无法确认目标轮次，请刷新会话后重试".into(),
                );
            }
        }
    }
    anchor_turn(parsed, anchor).ok_or_else(|| {
        "未能在转录本中定位该轮分叉点，请刷新会话后重试".into()
    })
}

/// 供 `ForkSupport` 能力表兼容入口使用的切点函数（与快照主流程共享核心逻辑）。
pub(super) fn fork_keep_count_pi(
    path: &Path,
    anchor: &ForkAnchor,
    parsed: &[crate::history::Message],
    accepted_frames: &HashSet<String>,
) -> Option<usize> {
    let snapshot = read_pi_snapshot_bounded(path).ok()?;
    let snap = PiSnapshot::parse(&snapshot, path, None).ok()?;
    let target_idx =
        locate_pi_target_entry(&snap, &snapshot, parsed, Some(anchor), accepted_frames).ok()?;
    if snap.is_tree_format {
        let raw_path = snap.walk_to_root(target_idx).ok()?;
        snap.validate_path_integrity(&raw_path, target_idx).ok()?;
    } else {
        let path_indices: Vec<usize> = (0..=target_idx).collect();
        snap.validate_path_integrity(&path_indices, target_idx).ok()?;
    }
    let has_later_substantive = snap.entries[target_idx + 1..]
        .iter()
        .any(is_substantive_entry);
    if has_later_substantive {
        Some(snap.entries[target_idx].source_line + 1)
    } else {
        Some(usize::MAX)
    }
}

/// 供 `ForkSupport` 能力表兼容入口使用的导出函数（直接基于单次快照构造并写出）。
pub(super) fn pi_copy_prefix(
    source_path: &Path,
    target_session_id: &str,
    keep_records: usize,
) -> Result<PathBuf, String> {
    let snapshot = read_pi_snapshot_bounded(source_path)?;
    // 先把快照截到 keep_records 行（保持与 `ForkSupport::copy_prefix` 契约一致）
    let sliced = if keep_records == usize::MAX {
        snapshot
    } else {
        let mut cursor = std::io::Cursor::new(&snapshot);
        let mut out = Vec::new();
        let mut line = Vec::new();
        for _ in 0..keep_records {
            line.clear();
            if cursor
                .read_until(b'\n', &mut line)
                .map_err(|e| format!("读取源转录本失败: {e}"))?
                == 0
            {
                break;
            }
            out.extend_from_slice(&line);
        }
        out
    };
    let snap = PiSnapshot::parse(&sliced, source_path, None)?;
    let source_id = snap
        .header
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let cwd = snap
        .header
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut prepared = prepare_pi_fork_from_snapshot(
        &sliced,
        source_path,
        &source_id,
        &cwd,
        String::new(),
        None,
        &HashSet::new(),
    )?;
    prepared.plan.target_session_id = target_session_id.to_string();
    prepared.write_with_title("").map(|(_, path)| path)
}

/// 生成与 Pi `generateId` 同形的 8 位十六进制条目 id，避免与现有条目冲突。
fn generate_pi_entry_id(existing: &HashSet<String>) -> String {
    for _ in 0..100 {
        let candidate: String = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect();
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    uuid::Uuid::new_v4().to_string()
}
