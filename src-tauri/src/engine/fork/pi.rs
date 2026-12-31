//! Pi 会话分叉的切点、树路径剪裁与原生标题追加。
//!
//! Pi v2/v3 的 JSONL 是以 `id`/`parentId` 连接的树，允许在终端通过 `/tree`
//! 在单文件内切出多条分支（并可附带 `branch_summary`）。因此：
//! - 切点不能只看"下一条可见 user 之前"，必须限制在锚点 user 条目的子树内，
//!   否则紧跟在锚点轮之后、挂在更早祖先上的 `branch_summary` / `model_change`
//!   会被当成末尾 `leafId`，导致 Pi 恢复时丢掉用户刚点的那一轮；
//! - 复制分支时从目标 `leafId` 沿 `parentId` 回溯到根，只导出活跃单链（与 Pi
//!   原生 `SessionManager.createBranchedSession` 同口径），剥离废弃 `/tree` 分支；
//!   无 `id` 的 v1 老格式自动退回按行前缀复制；
//! - 登记分支时在末尾追加挂在当前 `leafId` 下的 `session_info` 记录写入分支标题，
//!   避免外部 Pi CLI `/resume` 列表仍显示原会话 `/name`。

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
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

/// 去掉行尾 `\n` 与紧随的 `\r`（与 `BufRead::lines` 一致）。
fn trim_line_ending(buffer: &mut Vec<u8>) {
    if buffer.last() == Some(&b'\n') {
        buffer.pop();
        if buffer.last() == Some(&b'\r') {
            buffer.pop();
        }
    }
}

/// Pi 会话 id 合法性校验，与 Pi CLI `assertValidSessionId` 同口径：
/// 首尾为 ASCII 字母或数字，中间只允许字母/数字/`.`/`_`/`-`，且不能以 `.jsonl` 结尾
/// （`--session <arg>` 对 `.jsonl` 后缀走路径分支而非 id 匹配）。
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
        && !value.to_ascii_lowercase().ends_with(".jsonl")
}

/// Pi 的记录级切点：在 `[anchor_line, next_user_line)` 窗口内找到属于锚点 user
/// 子树的最后一条记录，避免把紧随其后、挂在更早祖先上的 `branch_summary` 等
/// 跨分支条目误纳入分支末尾。
///
/// 无 `id` 的 v1 老格式自动退回 `next_user_line`（与 Claude 同口径）。
pub(super) fn fork_keep_count_pi(
    path: &Path,
    anchor: &ForkAnchor,
    parsed: &[crate::history::Message],
    accepted_frames: &HashSet<String>,
) -> Option<usize> {
    let user_ordinal = anchor_turn(parsed, anchor)?;
    let user_lines = {
        let file = std::fs::File::open(path).ok()?;
        crate::history::user_row_lines("pi", std::io::BufReader::new(file), accepted_frames)
    };
    let anchor_line = *user_lines.get(user_ordinal)?;
    if anchor_line == usize::MAX {
        return None;
    }
    let next_user_line = *user_lines.get(user_ordinal + 1)?;

    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut buffer = Vec::new();
    let mut anchor_id: Option<String> = None;
    let mut subtree: HashSet<String> = HashSet::new();
    let mut last_in_subtree: Option<usize> = None;
    let mut last_tree_line: Option<usize> = None;

    for index in 0usize.. {
        buffer.clear();
        let read = reader.read_until(b'\n', &mut buffer).ok()?;
        if read == 0 {
            break;
        }
        trim_line_ending(&mut buffer);
        let Ok(text) = std::str::from_utf8(&buffer) else {
            continue;
        };
        let Some(value) = parse_json_line(text.trim_start_matches('\u{feff}')) else {
            continue;
        };
        let Some(entry_id) = tree_entry_id(&value) else {
            continue;
        };
        last_tree_line = Some(index);
        if index == anchor_line {
            let id = entry_id.to_string();
            subtree.insert(id.clone());
            anchor_id = Some(id);
            last_in_subtree = Some(index);
        } else if index > anchor_line && index < next_user_line && anchor_id.is_some() {
            if tree_entry_parent_id(&value).is_some_and(|parent| subtree.contains(parent)) {
                subtree.insert(entry_id.to_string());
                last_in_subtree = Some(index);
            }
        }
    }

    if anchor_id.is_none() {
        return Some(next_user_line);
    }
    let end_line = last_in_subtree?;
    if next_user_line == usize::MAX && last_tree_line == Some(end_line) {
        Some(usize::MAX)
    } else {
        Some(end_line + 1)
    }
}

/// Pi 分支的落盘路径：与源文件同目录，命名为 `<UTC 时间戳>_<新id>.jsonl`，与 Pi
/// 原生 `SessionManager.createBranchedSession`（`toISOString().replace(/[:.]/g, "-")`）
/// 保持一致。放在源会话同目录即可沿用 Pi 的 cwd 编码目录与发现规则。
pub(super) fn pi_branch_path<Tz: chrono::TimeZone>(
    source_path: &Path,
    target_session_id: &str,
    now: chrono::DateTime<Tz>,
) -> Result<PathBuf, String> {
    let utc = now.with_timezone(&chrono::Utc);
    let file_ts = utc.format("%Y-%m-%dT%H-%M-%S-%3fZ");
    Ok(source_dir(source_path)?.join(format!("{file_ts}_{target_session_id}.jsonl")))
}

/// Pi 的身份改写：只改首个 `type == "session"` 头部行（前面可能存在 `title` 行，
/// 所以不假设它一定是第 0 行）：
/// - `id` → 新 id（Pi `--session <id>` 扫目录匹配的就是这一字段）；
/// - `timestamp` → 分支落盘时刻的 UTC ISO-8601；
/// - `parentSession` → 源会话文件路径（与 Pi 原生 `createBranchedSession` /
///   `forkFrom` 同形）；
/// - `cwd`、`version` 等其余字段原样保留（`discovery::pi_resume_matches` 依赖
///   原 `cwd` 校验工作区归属）。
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

struct PiRawLine {
    raw: Vec<u8>,
    entry_id: Option<String>,
    parent_id: Option<String>,
}

/// Pi 的分支导出：读取前缀 `[0, keep_records)`，改写首个 `type == "session"` 头部，
/// 对 v2/v3 树状会话沿末端 `leafId` 的 `parentId` 回溯到根，只写出活跃单链（剔除
/// `/tree` 留下的废弃分支）；对单链会话与无 `id` 的 v1 老格式保持原样复制（含坏行容忍）。
pub(super) fn pi_copy_prefix(
    source_path: &Path,
    target_session_id: &str,
    keep_records: usize,
) -> Result<PathBuf, String> {
    let now = chrono::Utc::now();
    let dest = pi_branch_path(source_path, target_session_id, now)?;
    if dest.exists() {
        return Err(format!("分支转录本路径已被占用: {}", dest.display()));
    }
    let timestamp = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    let mut reader = crate::history::open_line_reader("pi", source_path)?;
    let mut lines: Vec<PiRawLine> = Vec::new();
    let mut header_pos: Option<usize> = None;
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut leaf_pos: Option<usize> = None;
    let mut tree_entry_count = 0usize;

    let mut buffer: Vec<u8> = Vec::new();
    let mut source_index = 0usize;
    loop {
        if source_index >= keep_records {
            break;
        }
        buffer.clear();
        let read = reader
            .read_until(b'\n', &mut buffer)
            .map_err(|e| format!("读取源转录本失败: {e}"))?;
        if read == 0 {
            break;
        }
        trim_line_ending(&mut buffer);
        source_index += 1;
        if buffer.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }

        let mut raw = buffer.clone();
        let mut entry_id = None;
        let mut parent_id = None;
        if let Ok(text) = std::str::from_utf8(&buffer) {
            if let Ok(mut value) =
                serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}'))
            {
                if header_pos.is_none()
                    && pi_rewrite_identity(&mut value, target_session_id, &timestamp, source_path)
                {
                    raw = serde_json::to_string(&value)
                        .map_err(|e| format!("序列化记录失败: {e}"))?
                        .into_bytes();
                    header_pos = Some(lines.len());
                } else if let Some(id) = tree_entry_id(&value) {
                    let id = id.to_string();
                    parent_id = tree_entry_parent_id(&value).map(str::to_string);
                    let pos = lines.len();
                    by_id.insert(id.clone(), pos);
                    leaf_pos = Some(pos);
                    tree_entry_count += 1;
                    entry_id = Some(id);
                }
            }
        }
        lines.push(PiRawLine {
            raw,
            entry_id,
            parent_id,
        });
    }

    let Some(header_pos) = header_pos else {
        return Err(format!(
            "源转录本缺少 Pi 会话头（type=session）: {}",
            source_path.display()
        ));
    };

    // 决定最终写出的行序号列表：
    // - 有树条目时从 `leaf_pos` 沿 `parentId` 回溯到根；
    // - 若所有树条目都在活跃链上（普通单链会话），按原始顺序写出所有行（保留坏行容忍）；
    // - 若存在废弃分支（`/tree`），只写出 header 之前的前置行（如 `title`）+ header + 活跃单链。
    let output_indices: Vec<usize> = match leaf_pos {
        Some(start_pos) => {
            let mut active_chain: Vec<usize> = Vec::new();
            let mut visited: HashSet<&str> = HashSet::new();
            let mut current = Some(start_pos);
            while let Some(pos) = current {
                let line = &lines[pos];
                let Some(id) = line.entry_id.as_deref() else {
                    break;
                };
                if !visited.insert(id) {
                    break;
                }
                active_chain.push(pos);
                current = line
                    .parent_id
                    .as_deref()
                    .and_then(|parent| by_id.get(parent).copied());
            }
            active_chain.reverse();
            if active_chain.len() == tree_entry_count {
                (0..lines.len()).collect()
            } else {
                let mut indices = Vec::with_capacity(header_pos + 1 + active_chain.len());
                for i in 0..=header_pos {
                    if lines[i].entry_id.is_none() {
                        indices.push(i);
                    }
                }
                indices.extend(active_chain);
                indices
            }
        }
        None => (0..lines.len()).collect(),
    };

    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)
        .map_err(|e| format!("创建分支转录本失败: {e}"))?;

    let write_result = (|| -> Result<(), String> {
        for idx in output_indices {
            out.write_all(&lines[idx].raw)
                .map_err(|e| format!("写入分支转录本失败: {e}"))?;
            out.write_all(b"\n")
                .map_err(|e| format!("写入分支转录本失败: {e}"))?;
        }
        out.flush().map_err(|e| format!("刷新分支转录本失败: {e}"))
    })();

    if let Err(error) = write_result {
        drop(out);
        let _ = std::fs::remove_file(&dest);
        return Err(error);
    }
    Ok(dest)
}

/// 在 Pi 分支转录本末尾追加 `session_info` 标题记录（挂在当前 `leafId` 下），
/// 与 Pi CLI `SessionManager.appendSessionInfo` 同形，确保外部 Pi `/resume` 列表
/// 显示分支标题而非复制过来的源会话名称。
pub(super) fn append_pi_session_info(path: &Path, title: &str) -> Result<(), String> {
    let sanitized = title
        .split(['\r', '\n'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let sanitized = sanitized.trim();
    if sanitized.is_empty() {
        return Ok(());
    }

    let file = std::fs::File::open(path).map_err(|e| format!("读取分支转录本失败: {e}"))?;
    let mut reader = std::io::BufReader::new(file);
    let mut buffer = Vec::new();
    let mut existing_ids: HashSet<String> = HashSet::new();
    let mut leaf_id: Option<String> = None;
    let mut ends_with_newline = true;
    loop {
        buffer.clear();
        let read = reader
            .read_until(b'\n', &mut buffer)
            .map_err(|e| format!("读取分支转录本失败: {e}"))?;
        if read == 0 {
            break;
        }
        ends_with_newline = buffer.last() == Some(&b'\n');
        trim_line_ending(&mut buffer);
        let Ok(text) = std::str::from_utf8(&buffer) else {
            continue;
        };
        let Some(value) = parse_json_line(text.trim_start_matches('\u{feff}')) else {
            continue;
        };
        if let Some(id) = tree_entry_id(&value) {
            let id = id.to_string();
            existing_ids.insert(id.clone());
            leaf_id = Some(id);
        }
    }
    drop(reader);

    let entry_id = generate_pi_entry_id(&existing_ids);
    let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let record = serde_json::json!({
        "type": "session_info",
        "id": entry_id,
        "parentId": leaf_id,
        "timestamp": timestamp,
        "name": sanitized,
    });
    let line =
        serde_json::to_string(&record).map_err(|e| format!("序列化 Pi 标题记录失败: {e}"))?;

    let mut out = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|e| format!("打开分支转录本写入标题失败: {e}"))?;
    if !ends_with_newline {
        out.write_all(b"\n")
            .map_err(|e| format!("写入 Pi 标题记录失败: {e}"))?;
    }
    out.write_all(line.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .and_then(|_| out.flush())
        .map_err(|e| format!("写入 Pi 标题记录失败: {e}"))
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
