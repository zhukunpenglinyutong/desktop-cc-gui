//! Session-file discovery: enumerate per-engine session files on disk and
//! identify head-keyed engine files. The scan pipeline that consumes these
//! candidates lives in `scanner.rs`; deletion (`reader.rs`) shares the
//! anchor roots so a discoverable session is always deletable.
use super::{same_or_child, SessionFile};
use std::path::{Path, PathBuf};

mod antigravity;
mod codebuddy;
mod opencode;
mod qoder;

#[cfg(any(windows, test))]
pub(crate) use antigravity::agy_path_key;
pub(super) use antigravity::discover_agy;
#[cfg(test)]
pub(super) use codebuddy::{
    codebuddy_head_read_count, inject_codebuddy_head_io_error, reset_codebuddy_head_read_count,
};
pub(super) use codebuddy::{
    codebuddy_session_id, codebuddy_session_paths, codebuddy_transcripts, discover_codebuddy_in,
};
pub(super) use opencode::{
    discover_opencode, opencode_db_updated_times, opencode_db_visible_sessions,
    opencode_tree_file_superseded, opencode_tree_root,
};
pub(super) use qoder::{discover_qoder, qoder_transcript_conflicts_with_workspace};

/// Bounded head peek: parse up to `max_lines` JSON lines from the head of a
/// file (plain or zstd). Reads in 16 KiB chunks and stops as soon as
/// `max_lines` complete lines have arrived, so a file costs ~tens of KB,
/// never the full cap. Codex embeds its full base_instructions system
/// prompt in the `session_meta` line, so line 1 alone runs to tens of KB —
/// a fixed 16 KiB read truncated it mid-JSON and every newer rollout failed
/// identification, while a fixed 1 MiB read would pull ~1 GB per 1000 files
/// on a cold scan for lines it never uses. Total reads stay bounded by
/// MAX_HEAD_BYTES. Newer pi-family files prepend a `title` line before the
/// `session` line, so line 1 alone is not enough either.
fn peek_head_json_lines(
    path: &Path,
    zstd_compressed: bool,
    max_lines: usize,
) -> Vec<serde_json::Value> {
    try_peek_head_json_lines(path, zstd_compressed, max_lines).unwrap_or_default()
}

/// Fallible variant for callers that must not confuse an unreadable file with
/// a successfully inspected file carrying no usable identity.
fn try_peek_head_json_lines(
    path: &Path,
    zstd_compressed: bool,
    max_lines: usize,
) -> std::io::Result<Vec<serde_json::Value>> {
    use std::io::{BufReader, Read};
    const CHUNK_BYTES: usize = 16 * 1024;
    const MAX_HEAD_BYTES: usize = 1024 * 1024;
    let file = std::fs::File::open(path)?;
    let mut reader: Box<dyn Read> = if zstd_compressed {
        Box::new(zstd::stream::read::Decoder::new(BufReader::new(file))?)
    } else {
        Box::new(file)
    };
    let mut buf = Vec::new();
    // Incremental newline count: re-scanning the whole buffer per chunk is
    // O(n²) on a long head.
    let mut newline_count = 0usize;
    let mut eof = false;
    while newline_count < max_lines && buf.len() < MAX_HEAD_BYTES {
        let mut chunk = [0u8; CHUNK_BYTES];
        match reader.read(&mut chunk) {
            Ok(0) => {
                eof = true;
                break;
            }
            Ok(n) => {
                newline_count += chunk[..n].iter().filter(|&&b| b == b'\n').count();
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(error) => return Err(error),
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = head.split('\n').collect();
    if !eof {
        // The cap (or an unlucky chunk boundary) can leave the tail segment
        // mid-line; a partial line never parses, so drop it. At EOF the tail
        // is a complete final line.
        lines.pop();
    }
    Ok(lines
        .into_iter()
        .take(max_lines)
        .filter_map(|line| serde_json::from_str(line.trim_start_matches('\u{feff}').trim()).ok())
        .collect())
}

pub(super) fn discover_claude(workspace: &Path) -> Vec<SessionFile> {
    // The CLI's config root honors CLAUDE_CONFIG_DIR; pinning ~/.claude here
    // would lose the history of users who relocate it.
    let base = crate::engine::engine_home(Some("CLAUDE_CONFIG_DIR"), ".claude").join("projects");
    let mut out = Vec::new();
    let mut seen_sessions = std::collections::HashSet::new();
    for dir in claude_project_dirs(&base, workspace) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem == "history" || !seen_sessions.insert(stem.to_string()) {
                continue;
            }
            out.push(SessionFile {
                engine: "claude",
                session_id: stem.to_string(),
                workspace_path: workspace.to_string_lossy().to_string(),
                file_path: path,
            });
        }
    }
    out
}

/// Strip the `\\?\` verbatim prefix Windows `canonicalize` adds — the CLI
/// encodes the plain path, so the prefix would break the match.
fn strip_verbatim_prefix(path: &str) -> &str {
    path.strip_prefix(r"\\?\").unwrap_or(path)
}

/// Candidate `<projects>/<encoded>` dirs for one workspace. Windows terminals
/// disagree on drive-letter case, slash direction, and trailing separators,
/// and the CLI encodes whatever cwd spelling it saw — so try the raw
/// spelling, a trailing-separator-trimmed one, and the canonicalized path.
fn claude_project_dirs(base: &Path, workspace: &Path) -> Vec<PathBuf> {
    fn push(
        out: &mut Vec<PathBuf>,
        seen: &mut std::collections::HashSet<String>,
        base: &Path,
        spelling: &str,
    ) {
        if !spelling.is_empty() && seen.insert(spelling.to_string()) {
            out.push(base.join(super::claude_encode_project_path(spelling)));
        }
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let raw = workspace.to_string_lossy().to_string();
    let trimmed = raw.trim_end_matches(['/', '\\']).to_string();
    push(&mut out, &mut seen, base, &raw);
    push(&mut out, &mut seen, base, &trimmed);
    for spelling in [&raw, &trimmed] {
        if let Ok(canonical) = std::fs::canonicalize(spelling) {
            let canonical = strip_verbatim_prefix(&canonical.to_string_lossy()).to_string();
            push(&mut out, &mut seen, base, &canonical);
        }
    }
    out
}

/// v0.9 managed provider homes (`~/.ccgui/<engine>-provider-homes/<id>/`):
/// sessions launched under a managed provider profile wrote into these
/// CLI-home-shaped dirs. Scanned so users upgrading from v0.9 keep that
/// history instead of watching it vanish from the sidebar.
fn legacy_provider_homes(dir_name: &str) -> Vec<PathBuf> {
    let root = crate::paths::legacy_home().join(dir_name);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

pub(super) fn discover_kimi(workspace: &Path) -> Vec<SessionFile> {
    let homes = dir_session_anchor_roots("kimi");
    let mut out = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    for base in homes {
        for file in discover_kimi_in(&base, workspace) {
            if seen_paths.insert(file.file_path.clone()) {
                out.push(file);
            }
        }
    }
    out
}

fn discover_kimi_in(base: &Path, workspace: &Path) -> Vec<SessionFile> {
    let Ok(raw) = std::fs::read_to_string(base.join("session_index.jsonl")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let work_dir = value
            .get("workDir")
            .or_else(|| value.get("work_dir"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if work_dir.is_empty() || !same_or_child(Path::new(work_dir), workspace) {
            continue;
        }
        let session_id = value
            .get("sessionId")
            .or_else(|| value.get("session_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let session_dir = value
            .get("sessionDir")
            .or_else(|| value.get("session_dir"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if session_id.is_empty() || session_dir.is_empty() {
            continue;
        }
        let wire = PathBuf::from(&session_dir)
            .join("agents")
            .join("main")
            .join("wire.jsonl");
        if wire.is_file() {
            out.push(SessionFile {
                engine: "kimi",
                session_id,
                workspace_path: workspace.to_string_lossy().to_string(),
                file_path: wire,
            });
        }
    }
    out
}

fn grok_url_decode(encoded: &str) -> String {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &encoded[i + 1..i + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub(super) fn discover_grok(workspace: &Path) -> Vec<SessionFile> {
    let roots = dir_session_anchor_roots("grok");
    let mut out = Vec::new();
    for root in roots {
        out.extend(discover_grok_in(&root, workspace));
    }
    out
}

/// 目录型引擎(kimi/grok/dsh)会话目录的锚定根。kimi 的会话目录直接落在
/// 各 home 下(session_index 记录绝对路径);grok/dsh 落在 <home>/sessions/
/// 的 cwd 子目录下。发现(本模块)与删除(reader)共用这一份,保证
/// 「扫得到的会话必然删得掉」——v0.9 的 legacy/provider home 也在其列。
pub(crate) fn dir_session_anchor_roots(engine: &str) -> Vec<PathBuf> {
    match engine {
        "kimi" => {
            // Current CLI home, the v0.9-era CLI home (`~/.kimi`, KIMI_HOME
            // override), and every v0.9 managed provider home.
            let mut homes = vec![crate::engine::engine_home(None, ".kimi-code")];
            homes.push(crate::engine::engine_home(Some("KIMI_HOME"), ".kimi"));
            homes.extend(legacy_provider_homes("kimi-provider-homes"));
            homes
        }
        "grok" => {
            let mut roots = vec![crate::engine::engine_home(None, ".grok").join("sessions")];
            roots.extend(
                legacy_provider_homes("grok-provider-homes")
                    .into_iter()
                    .map(|home| home.join("sessions")),
            );
            roots
        }
        "dsh" => vec![crate::engine::engine_home(Some("DSH_HOME"), ".dsh").join("sessions")],
        // minimax: 会话目录落在 <data>/v2/sessions/<日期>/…-session_<id>/ 下,
        // db 行的 history_relative_dir 记录相对路径;锚定根与发现同源。
        "minimax" => {
            vec![
                crate::engine::engine_home(Some("MINIMAX_DATA_DIR"), ".minimax")
                    .join("v2")
                    .join("sessions"),
            ]
        }
        _ => Vec::new(),
    }
}

fn discover_grok_in(sessions_root: &Path, workspace: &Path) -> Vec<SessionFile> {
    let Ok(cwd_dirs) = std::fs::read_dir(sessions_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for cwd_entry in cwd_dirs.flatten() {
        let cwd_dir = cwd_entry.path();
        if !cwd_dir.is_dir() {
            continue;
        }
        let decoded = grok_url_decode(&cwd_entry.file_name().to_string_lossy());
        if !same_or_child(Path::new(&decoded), workspace) {
            continue;
        }
        let Ok(session_dirs) = std::fs::read_dir(&cwd_dir) else {
            continue;
        };
        for session_entry in session_dirs.flatten() {
            let session_dir = session_entry.path();
            if !session_dir.is_dir() {
                continue;
            }
            let chat = session_dir.join("chat_history.jsonl");
            if !chat.is_file() {
                continue;
            }
            let session_id = session_entry.file_name().to_string_lossy().to_string();
            if session_id.is_empty() {
                continue;
            }
            out.push(SessionFile {
                engine: "grok",
                session_id,
                workspace_path: workspace.to_string_lossy().to_string(),
                file_path: chat,
            });
        }
    }
    out
}

/// MiniMax Code indexes its conversations in the runtime sqlite
/// (`<data>/v2/sqlite/runtime-state.sqlite`, columns `workspace_dir` /
/// `history_relative_dir`); transcripts live at
/// `<data>/v2/sessions/<history_relative_dir>/messages.jsonl`. The dated
/// directory names carry no workspace, so the db row is the only
/// workspace→session link.
pub(super) fn discover_minimax(workspace: &Path) -> Vec<SessionFile> {
    let data_dir = crate::engine::engine_home(Some("MINIMAX_DATA_DIR"), ".minimax");
    let sessions_root = data_dir.join("v2").join("sessions");
    let db_path = data_dir
        .join("v2")
        .join("sqlite")
        .join("runtime-state.sqlite");
    let mut out = Vec::new();
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return out;
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT session_id, COALESCE(workspace_dir, ''), COALESCE(project_workspace_dir, ''), \
         COALESCE(history_relative_dir, '') FROM local_runtime_sessions \
         WHERE session_kind = 'conversation' AND visibility = 'visible' AND archived = 0",
    ) else {
        return out;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    }) else {
        return out;
    };
    for (session_id, workspace_dir, project_dir, relative) in rows.flatten() {
        let session_id = session_id.trim();
        let relative = relative.trim().trim_matches('/');
        if session_id.is_empty() || relative.is_empty() {
            continue;
        }
        let matches = |session_workspace: &str| {
            !session_workspace.is_empty() && same_or_child(Path::new(session_workspace), workspace)
        };
        if !matches(workspace_dir.trim()) && !matches(project_dir.trim()) {
            continue;
        }
        // The db row can outlive a GUI-side delete (the CLI keeps its own
        // ledger); a missing transcript simply drops out of the list.
        let messages = sessions_root.join(relative).join("messages.jsonl");
        if !messages.is_file() {
            continue;
        }
        out.push(SessionFile {
            engine: "minimax",
            session_id: session_id.to_string(),
            workspace_path: workspace.to_string_lossy().to_string(),
            file_path: messages,
        });
    }
    out
}

/// Codex Desktop / `codex exec` writes one rollout per spawned subagent.
/// Those files reuse the parent's first user line as the title, so listing
/// them next to the parent looks like duplicate conversations. The live
/// turn already surfaces them in the subagent strip.
fn is_codex_subagent_source(source: &serde_json::Value) -> bool {
    source
        .get("subagent")
        .map(|v| v.is_object() || v.as_bool() == Some(true))
        .unwrap_or(false)
}

fn is_codex_subagent_head(head: &serde_json::Value) -> bool {
    head.get("type").and_then(|v| v.as_str()) == Some("session_meta")
        && head
            .get("payload")
            .and_then(|p| p.get("source"))
            .is_some_and(is_codex_subagent_source)
}

pub(super) fn is_codex_subagent_file(path: &Path) -> bool {
    peek_head_json_lines(
        path,
        crate::engine::codex_usage::compressed_rollout(path),
        8,
    )
    .iter()
    .any(is_codex_subagent_head)
}

/// DSH writes one session file per spawned child. The header stamps
/// `origin: "subagent"` (and a positive `delegationDepth`); listing those
/// next to the parent looks like leftover review chats. The live turn
/// already surfaces them in the subagent strip.
fn is_dsh_subagent_source(source: &serde_json::Value) -> bool {
    if source.get("origin").and_then(|v| v.as_str()) == Some("subagent") {
        return true;
    }
    source
        .get("delegationDepth")
        .and_then(|v| v.as_i64())
        .is_some_and(|depth| depth > 0)
}

fn is_dsh_subagent_head(head: &serde_json::Value) -> bool {
    head.get("type").and_then(|v| v.as_str()) == Some("session") && is_dsh_subagent_source(head)
}

pub(super) fn is_dsh_subagent_file(path: &Path) -> bool {
    peek_head_json_lines(path, true, 8)
        .iter()
        .any(is_dsh_subagent_head)
}

/// Pi resolves project resources from the session header. For permission
/// checks we need its exact cwd, including any trailing spaces, not the
/// normalized spelling used to attribute sessions in the sidebar.
pub(crate) fn pi_resume_matches(path: &Path, session_id: &str, root: &Path) -> bool {
    let heads = peek_head_json_lines(path, false, 8);
    let Some(head) = heads.iter().find(|line| line["type"] == "session") else {
        return false;
    };
    let Some(cwd) = head["cwd"].as_str().map(Path::new) else {
        return false;
    };
    head["id"].as_str() == Some(session_id)
        && cwd.is_absolute()
        && dunce::canonicalize(cwd).is_ok_and(|actual| actual == root)
}

/// Engine file identity from the first JSON line (codex session_meta /
/// pi-family & dsh session line). Returns (session_id, cwd).
pub(super) fn identify_head(engine: &str, path: &Path) -> Option<(String, String)> {
    let expected = match engine {
        "codex" => "session_meta",
        "pi" | "omp" | "dsh" => "session",
        _ => return None,
    };
    // Scan the first few head lines: newer pi-family files prepend a
    // `title` line before the `session` line.
    let compressed = engine == "dsh"
        || (engine == "codex" && crate::engine::codex_usage::compressed_rollout(path));
    for head in peek_head_json_lines(path, compressed, 8) {
        if head.get("type").and_then(|v| v.as_str()) != Some(expected) {
            continue;
        }
        let source = if engine == "codex" {
            head.get("payload")?
        } else {
            &head
        };
        if engine == "codex" && source.get("source").is_some_and(is_codex_subagent_source) {
            return None;
        }
        if engine == "dsh" && is_dsh_subagent_source(source) {
            return None;
        }
        let id = source.get("id").and_then(|v| v.as_str())?.trim();
        let cwd = source.get("cwd").and_then(|v| v.as_str())?.trim();
        if id.is_empty() || cwd.is_empty() {
            return None;
        }
        return Some((id.to_string(), cwd.to_string()));
    }
    None
}

pub(super) fn codex_homes() -> Vec<PathBuf> {
    // Beyond the active home, every v0.9 managed provider home keeps its
    // own sessions tree.
    let mut homes = vec![crate::engine::codex_home()];
    homes.extend(legacy_provider_homes("codex-provider-homes"));
    homes
}

/// Codex rollout files (readdir only, no content reads).
pub(super) fn codex_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for home in codex_homes() {
        for root in [home.join("sessions"), home.join("archived_sessions")] {
            collect_codex_rollouts(root, &mut out);
        }
    }
    crate::engine::codex_usage::prefer_plain_rollouts(&mut out, |path| path);
    out
}

fn collect_codex_rollouts(root: PathBuf, out: &mut Vec<PathBuf>) {
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                // A fork's private history prefix is not a standalone thread.
                if entry.file_name() != crate::engine::codex_usage::REPLAY_DIR {
                    stack.push(path);
                }
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(crate::engine::codex_usage::rollout_stem)
                .is_some()
            {
                out.push(path);
            }
        }
    }
}

pub(super) fn pi_family_candidates(home_dir_name: &str) -> Vec<PathBuf> {
    let root = crate::engine::engine_home(None, home_dir_name)
        .join("agent")
        .join("sessions");
    let mut out = Vec::new();
    let Ok(cwd_dirs) = std::fs::read_dir(&root) else {
        return out;
    };
    for cwd_entry in cwd_dirs.flatten() {
        let Ok(files) = std::fs::read_dir(cwd_entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                out.push(path);
            }
        }
    }
    out
}

/// Canonical compressed DSH log generation. v0 is `session.jsonl.zstd`;
/// later formats are `session.vN.jsonl.zstd` (no leading zeros).
pub(crate) fn dsh_log_generation(name: &str) -> Option<u32> {
    const SUFFIX: &str = ".jsonl.zstd";
    let stem = name.strip_suffix(SUFFIX)?;
    if stem == "session" {
        return Some(0);
    }
    let digits = stem.strip_prefix("session.v")?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn dsh_session_log(dir: &Path) -> Option<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return None;
    };
    let mut best: Option<(u32, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(generation) = dsh_log_generation(name) else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|(current, _)| generation > *current)
        {
            best = Some((generation, path));
        }
    }
    best.map(|(_, path)| path)
}

pub(super) fn dsh_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in dir_session_anchor_roots("dsh") {
        let Ok(cwd_dirs) = std::fs::read_dir(&root) else {
            continue;
        };
        for cwd_entry in cwd_dirs.flatten() {
            let Ok(session_dirs) = std::fs::read_dir(cwd_entry.path()) else {
                continue;
            };
            for session_entry in session_dirs.flatten() {
                if let Some(file) = dsh_session_log(&session_entry.path()) {
                    out.push(file);
                }
            }
        }
    }
    out
}

pub(super) fn path_is_under(path: &str, home: &Path) -> bool {
    let path = Path::new(path);
    if path.starts_with(home) {
        return true;
    }
    match (std::fs::canonicalize(path), std::fs::canonicalize(home)) {
        (Ok(path), Ok(home)) => path.starts_with(home),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
