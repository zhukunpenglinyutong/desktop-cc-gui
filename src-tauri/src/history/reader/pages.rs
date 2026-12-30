use super::*;

/// One cache entry: the parse plus the subagent fold over all its messages,
/// so paging cuts the fold at the page start instead of refolding the whole
/// prefix on every turn of the page. The fold derives from `parsed.messages`
/// alone, so it invalidates with the same stat key.
pub(super) struct CachedSession {
    pub(super) parsed: ParsedSession,
    pub(super) fold: SubagentFold,
    /// Computed once on a miss, never by an ordinary paging cache hit.
    pub(super) footprint: usize,
}

impl CachedSession {
    /// Parses outside the shared cache do not consume its byte budget.
    pub(super) fn untracked(parsed: ParsedSession) -> Self {
        Self {
            fold: subagent_fold(&parsed.messages),
            parsed,
            footprint: 0,
        }
    }
}

/// Parsed sessions keyed by (path, size, mtime_ms, accepted-frame signature):
/// paging re-slices a cached parse instead of re-reading the file. The
/// signature belongs in the key because recording a newly accepted frame
/// changes what the parse must hide while the file's stat key is unchanged.
/// Explicit reload bypasses this key and replaces only the selected path;
/// supplemental native files and SQLite WAL writes need not change its stat.
/// Bounded two ways: 32 entries and a ~128MB byte budget. Parsed images are
/// store references (see `history::images`), but long text and tool payloads
/// still make an entry heavy.
pub(super) static PARSED_CACHE: LazyLock<
    Mutex<HashMap<(PathBuf, i64, i64, String), Arc<CachedSession>>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));
pub(super) static PARSED_CACHE_BYTES: LazyLock<Mutex<usize>> = LazyLock::new(|| Mutex::new(0));
/// Bumped (under the cache lock) by every [`forget_parsed_session`]. A parse
/// that began before a save may have read the old source under a stat key the
/// save did not move, so it is served but never published once this changed.
pub(super) static PARSED_CACHE_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
/// 测试专用：全进程共用缓存，别的测试的保存会作废正在发布的解析。依赖"解析已发布"
/// 的测试持写锁独占，`forget_parsed_session` 持读锁，二者不再交错。
#[cfg(test)]
pub(super) static PARSED_CACHE_TEST_GATE: parking_lot::RwLock<()> = parking_lot::RwLock::new(());

const PARSED_CACHE_CAPACITY: usize = 32;
const PARSED_CACHE_BUDGET_BYTES: usize = 128 * 1024 * 1024;

/// One page travels as a single IPC reply / WebSocket frame. Images are no
/// longer inline (see `history::images`), but text and retained tool payloads
/// can still be large enough on their own, so a count-only slice is not a
/// bound. Count the serialized page, including the fold and JSON escaping.
/// One oversized visible row travels alone so its cursor can still advance.
pub(super) const PAGE_BYTES_BUDGET: usize = 2 * 1024 * 1024;
pub(super) const OUTPUT_PREVIEW_BYTES: usize = 1024;

/// Rough in-memory footprint of one parsed session. Text and images used to
/// be the whole story, but tool-result-heavy sessions keep most of their
/// bytes in retained payloads: an hourly task's omp transcript measured
/// 28MB of `result.details` against 18MB of chat text, so a text-only sum
/// lets the 128MB budget admit multiples of itself.
fn value_footprint(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(s) => s.len(),
        serde_json::Value::Array(items) => {
            items.iter().map(value_footprint).sum::<usize>() + items.len() * 32
        }
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(k, v)| k.len() + value_footprint(v) + 32)
            .sum::<usize>(),
        _ => 8,
    }
}

fn todo_footprint(todos: &crate::engine::TodosPayload) -> usize {
    todos
        .items
        .iter()
        .map(|i| i.content.len() + i.status.len() + i.id.as_deref().map(str::len).unwrap_or(0) + 32)
        .sum()
}

pub(super) fn message_footprint(m: &Message) -> usize {
    m.text.len()
        + m.images.iter().map(|i| i.len()).sum::<usize>()
        + m.ts.as_deref().map(str::len).unwrap_or(0)
        + m.path.as_deref().map(str::len).unwrap_or(0)
        + m.tool_call_id.as_deref().map(str::len).unwrap_or(0)
        + m.model.as_deref().map(str::len).unwrap_or(0)
        + m.effort.as_deref().map(str::len).unwrap_or(0)
        + m.args.as_ref().map(value_footprint).unwrap_or(0)
        + m.result.as_ref().map(value_footprint).unwrap_or(0)
        + m.usage.as_ref().map(value_footprint).unwrap_or(0)
        + m.todos.as_ref().map(todo_footprint).unwrap_or(0)
        + 128
}

pub(super) fn parsed_footprint(parsed: &ParsedSession) -> usize {
    parsed.messages.iter().map(message_footprint).sum()
}

/// Drop every cached parse of one source after the app rewrote it. A native
/// save need not change the cache key's stat: an OpenCode tree edit can touch
/// only part files under unchanged session metadata, SQLite writes land in WAL.
pub(crate) fn forget_parsed_session(path: &Path) {
    #[cfg(test)]
    let _gate = PARSED_CACHE_TEST_GATE.read();
    let mut cache = PARSED_CACHE.lock();
    let mut bytes = PARSED_CACHE_BYTES.lock();
    cache.retain(|(cached_path, ..), previous| {
        if cached_path == path {
            *bytes -= previous.footprint;
            false
        } else {
            true
        }
    });
    PARSED_CACHE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// Parse for display: inline images leave as store references (see
/// `history::images`) before the rows are cached or paged. Search indexing and
/// fork call `parse_session_file` directly and never write to the store.
pub(super) fn parse_for_page(
    engine: &str,
    path: &Path,
    accepted_frames: &HashSet<String>,
) -> Result<ParsedSession, String> {
    let mut parsed = parse_session_file(engine, path, accepted_frames)?;
    crate::history::images::externalize_messages(&mut parsed.messages);
    Ok(parsed)
}

pub(super) fn cached_session(
    engine: &str,
    path: &Path,
    accepted_frames: &HashSet<String>,
    accepted_signature: &str,
    force_reload: bool,
) -> Result<Arc<CachedSession>, String> {
    let generation = PARSED_CACHE_GENERATION.load(std::sync::atomic::Ordering::SeqCst);
    let Some((size, mtime_ms)) = crate::history::stat_signature(path) else {
        // Unstattable file: let the parse produce the real error.
        let parsed = parse_for_page(engine, path, accepted_frames)?;
        return Ok(Arc::new(CachedSession::untracked(parsed)));
    };
    let key = (
        path.to_path_buf(),
        size,
        mtime_ms,
        accepted_signature.to_string(),
    );
    if !force_reload {
        if let Some(hit) = PARSED_CACHE.lock().get(&key) {
            return Ok(Arc::clone(hit));
        }
    }
    let parsed = parse_for_page(engine, path, accepted_frames)?;
    let fold = subagent_fold(&parsed.messages);
    // The fold's cloned delegation rows count toward the budget too.
    let footprint = parsed_footprint(&parsed)
        + fold
            .iter()
            .map(|(_, row)| message_footprint(row))
            .sum::<usize>();
    let cached = Arc::new(CachedSession {
        parsed,
        fold,
        footprint,
    });
    Ok(publish_parse(key, path, cached, force_reload, generation))
}

/// Cache a finished parse unless a save evicted the cache while it ran.
pub(super) fn publish_parse(
    key: (PathBuf, i64, i64, String),
    path: &Path,
    cached: Arc<CachedSession>,
    force_reload: bool,
    generation: u64,
) -> Arc<CachedSession> {
    let footprint = cached.footprint;
    let mut cache = PARSED_CACHE.lock();
    if PARSED_CACHE_GENERATION.load(std::sync::atomic::Ordering::SeqCst) != generation {
        return cached;
    }
    // An ordinary miss may finish after a forced same-stat reload. Keep the
    // already-published parse rather than overwriting it with that older read.
    if !force_reload {
        if let Some(hit) = cache.get(&key) {
            return Arc::clone(hit);
        }
    }
    let mut bytes = PARSED_CACHE_BYTES.lock();
    // Replace all previous stat/frame versions of this source, but never the
    // other session addresses within a shared OpenCode SQLite database.
    cache.retain(|(cached_path, ..), previous| {
        if cached_path == path {
            *bytes -= previous.footprint;
            false
        } else {
            true
        }
    });
    // Oversized parses can still supply the requested page without making the
    // bounded cache oversized or clearing unrelated sessions to admit them.
    if footprint > PARSED_CACHE_BUDGET_BYTES {
        return cached;
    }
    while cache.len() >= PARSED_CACHE_CAPACITY || *bytes + footprint > PARSED_CACHE_BUDGET_BYTES {
        let Some(victim) = cache.keys().next().cloned() else {
            break;
        };
        if let Some(previous) = cache.remove(&victim) {
            *bytes -= previous.footprint;
        }
    }
    *bytes += footprint;
    cache.insert(key, Arc::clone(&cached));
    cached
}

/// The fold over a whole session, each row tagged with the index of the
/// message whose processing emitted it: a delegation or boundary row tags its
/// own index, a user row tags the index of the delegation or boundary that
/// closes its turn, and the trailing unclosed user tags `usize::MAX`. Paging
/// cuts this at the page start — see `subagent_history_until`.
type SubagentFold = Vec<(usize, Message)>;

/// Keep the inputs the subagent fold consumes, not old chat bodies or tool output.
/// Turn boundaries remain so a reopened session never treats an old spawn as new.
pub(super) fn subagent_fold(messages: &[Message]) -> SubagentFold {
    let mut rows = SubagentFold::new();
    // A report can arrive after the cut, even after the call's turn ended.
    // Index explicit bindings across the session, regardless of lifecycle state.
    // Never infer a call from a bare task id: it can name multiple generations.
    let task_calls: HashSet<&str> = messages
        .iter()
        .filter(|row| row.role == "__agent_status__")
        .filter_map(|row| row.result.as_ref()?.get("claudeTask")?.get("tool_use_id")?.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .collect();
    let mut last_user = None;
    let mut needs_boundary = false;
    for (index, message) in messages.iter().enumerate() {
        if message.role == "__agent_status__" {
            rows.push((index, subagent_history_row(message, true)));
            continue;
        }
        if message.role == "user" {
            last_user = Some(message);
            continue;
        }
        let delegation = message.role == "tool"
            && (message.tool_call_id.as_deref().is_some_and(|id| task_calls.contains(id))
                || is_subagent_history_tool(message));
        let boundary = needs_boundary && matches!(message.role.as_str(), "assistant" | "thinking");
        if !delegation && !boundary {
            continue;
        }
        if let Some(user) = last_user.take() {
            rows.push((index, subagent_history_row(user, false)));
        }
        rows.push((index, subagent_history_row(message, delegation)));
        needs_boundary = delegation;
    }
    if !rows.is_empty() {
        if let Some(user) = last_user {
            rows.push((usize::MAX, subagent_history_row(user, false)));
        }
    }
    rows
}

/// The fold of one prefix, kept for tests as the reference the cached
/// truncation is pinned against.
#[cfg(test)]
pub(super) fn subagent_history(messages: &[Message]) -> Vec<Message> {
    subagent_fold(messages)
        .into_iter()
        .map(|(_, row)| row)
        .collect()
}

/// Cut a full-session fold at `start`, byte-identical to folding
/// `messages[..start]` directly. Rows triggered before the cut keep the order
/// the prefix fold emits them in; the pending user at the cut is appended
/// exactly when the prefix fold would — its turn was never closed inside the
/// prefix (even when the full fold spends it on a delegation past the cut, or
/// a newer user replaces it and it never appears there at all).
pub(super) fn subagent_history_until(
    messages: &[Message],
    fold: &SubagentFold,
    start: usize,
) -> Vec<Message> {
    let mut rows: Vec<Message> = fold
        .iter()
        .take_while(|(trigger, _)| *trigger < start)
        .map(|(_, row)| row.clone())
        .collect();
    if rows.is_empty() {
        return rows;
    }
    let Some(user_index) = messages[..start].iter().rposition(|m| m.role == "user") else {
        return rows;
    };
    // Only a delegation or boundary spends the pending user. Async status
    // snapshots retain their own position without closing a conversational turn.
    let closed = fold.iter().any(|(trigger, row)| {
        user_index < *trigger && *trigger < start && row.role != "__agent_status__"
    });
    if !closed {
        rows.push(subagent_history_row(&messages[user_index], false));
    }
    rows
}

fn is_subagent_history_tool(message: &Message) -> bool {
    if message.todos.is_some() || message.result.as_ref().is_some_and(|result| {
        result["isError"] == true || result["is_error"] == true || result["status"] == "failed"
    }) {
        return true;
    }
    if message.args.as_ref().is_some_and(|args| {
        args.get("tasks").is_some()
            || args.get("command").is_some_and(|v| v.as_str().is_some_and(|cmd| {
                let title = message.text.trim();
                !title.is_empty() && cmd.trim_start().starts_with(title)
            }))
            || args.get("ids").is_some()
            || args.get("todos").is_some()
            || args.get("op").is_some()
            || ["run_in_background", "background", "is_background", "isDaemon", "persistent"]
                .iter().any(|key| args[*key] == true)
    }) {
        return true;
    }
    if message.result.as_ref().and_then(|result| result.get("details")).is_some_and(|details| {
        ["jobs", "peers", "progress", "phases"].iter().any(|key| details.get(key).is_some())
            || details.get("op").and_then(serde_json::Value::as_str) == Some("jobs")
    }) {
        return true;
    }
    let head = message.text.split('·').next().unwrap_or_default().trim().to_ascii_lowercase();
    // TaskOutput / TaskStop are receipts in their own right. Shell calls can
    // also be persistent without a flag (e.g. pnpm dev). Let the graph apply
    // its command parser to those candidates, even without native telemetry.
    if matches!(head.replace('-', "_").as_str(),
        "taskstop" | "task_stop" | "kill_shell" | "stop_background"
        | "taskoutput" | "task_output" | "bash_output"
        | "background_task" | "bg_task" | "bash_background" | "start_background"
        | "shell" | "shell_command" | "run_shell_command" | "exec" | "exec_command"
        | "run_command" | "terminal" | "command" | "command_execution"
    ) || matches!(head.split_whitespace().next(),
        Some("powershell" | "pwsh" | "cmd" | "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish")
    ) {
        return true;
    }
    let first = head.split(|c: char| c.is_whitespace() || c == '/' || c == '\\').next().unwrap_or_default().replace('-', "_");
    matches!(first.as_str(), "task" | "agent" | "agentswarm" | "spawn" | "spawnagent" | "spawn_agent" | "spawn_subagent"
        | "workflow" | "run_workflow" | "pipeline" | "dispatch" | "dispatch_agent" | "delegate" | "todo")
        || ["spawn agent", "agent swarm", "agent_swarm", "workflow", "subagent", "todo"].iter().any(|name| head.contains(name))
}

// Match the two native function_call_output headers accepted by
// historyExitCode in shell-commands.ts. Command output after "Output:" is
// untrusted, even when a line in it looks exactly like an exit report.
fn codex_header_exit(text: &str) -> Option<i64> {
    static HEADER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"\A(?:",
            r"(?:Chunk ID: \S+\r?\n)?Wall time: [0-9.]+ seconds\r?\n",
            r"Process exited with code (-?[0-9]+)\r?\n(?:Original token count: [0-9]+\r?\n)?",
            r"|Exit code: (-?[0-9]+)\r?\nWall time: [0-9.]+ seconds\r?\n",
            r")Output:"
        ))
        .expect("Codex receipt header")
    });
    let captures = HEADER.captures(text)?;
    let code = captures
        .get(1)
        .or_else(|| captures.get(2))?
        .as_str()
        .parse::<i64>()
        .ok()?;
    (code.unsigned_abs() <= (1 << 53) - 1).then_some(code)
}

pub(super) fn summary_result(result: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    let mut state = serde_json::Map::new();
    for key in [
        "details", "claudeTask", "receiptOrder", "isError", "is_error", "status",
        "exitCode", "exit_code", "partialResult", "killed", "signal", "exitSignal",
        "signal_code", "signalCode", "exit_signal", "success", "subtype",
        "task_id", "taskId", "backgroundTaskId", "outputTruncated",
    ] {
        if let Some(value) = result.get(key) {
            state.insert(key.into(), value.clone());
        }
    }
    for error in ["error", "failure"].iter().filter_map(|key| result.get(key)) {
        if error == true || error.as_object().is_some_and(|m| !m.is_empty())
            || error.as_array().is_some_and(|a| !a.is_empty())
            || error.as_str().is_some_and(|s| !s.trim().is_empty())
        {
            state.insert("isError".into(), Value::Bool(true));
        }
    }
    // Keep short string receipts as strings: legacy background tools encode
    // their task id and launch state in the text. Long logs need a fetch flag.
    if let Some(text) = result.as_str() {
        if text.len() <= OUTPUT_PREVIEW_BYTES {
            return result.clone();
        }
        if let Some(code) = codex_header_exit(text) {
            state.insert("exitCode".into(), code.into());
        }
    }
    // Keep only numeric exit evidence from nested Codex metadata. Copying
    // the whole metadata object could bypass the preview budget.
    if let Some(metadata) = result.get("metadata") {
        let mut exits = serde_json::Map::new();
        for key in ["exit_code", "exitCode"] {
            if let Some(code) = metadata.get(key).and_then(Value::as_i64) {
                if code.unsigned_abs() <= (1 << 53) - 1 {
                    exits.insert(key.into(), code.into());
                }
            }
        }
        if !exits.is_empty() {
            state.insert("metadata".into(), Value::Object(exits));
        }
    }
    let mut remaining = OUTPUT_PREVIEW_BYTES;
    for key in ["aggregatedOutput", "stdout", "stderr", "output", "text"] {
        let text = result.get(key).and_then(Value::as_str).or_else(|| {
            if key == "aggregatedOutput" { result.as_str() } else { None }
        });
        if let Some(text) = text {
            let mut end = remaining.min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            state.insert(key.into(), Value::String(text[..end].to_owned()));
            remaining -= end;
            if end < text.len() {
                state.insert("outputTruncated".into(), Value::Bool(true));
            }
        }
    }
    if state.is_empty() { Value::Bool(true) } else { Value::Object(state) }
}

fn subagent_history_row(message: &Message, delegation: bool) -> Message {
    Message {
        seq: message.seq,
        role: message.role.clone(),
        text: if delegation {
            message.text.clone()
        } else {
            String::new()
        },
        ts: message.ts.clone(),
        path: None,
        compact_command_seq: None,
        tool_call_id: message.tool_call_id.clone(),
        args: if delegation {
            message.args.clone()
        } else {
            None
        },
        // Status snapshots and result presence matter; the full output still
        // lives in the paginated timeline and need not cross IPC twice.
        result: if delegation {
            message.result.as_ref().map(summary_result)
        } else { None },
        todos: if delegation { message.todos.clone() } else { None },
        usage: None,
        model: None,
        effort: None,
        duration_ms: None,
        images: Vec::new(),
    }
}

/// Count JSON escapes, delimiters and field names without allocating a second
/// copy of a potentially multi-megabyte result.
fn json_bytes(value: &impl Serialize) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).expect("history contains JSON values only");
    counter.0
}

/// Reclaim preview bytes first. A row still carries its call, status and
/// sequence so the drawer can request the unabridged result.
fn trim_previews(rows: &mut [Message], mut bytes: usize, budget: usize) -> usize {
    for row in rows {
        if bytes <= budget { break; }
        let Some(result) = row.result.as_mut().and_then(serde_json::Value::as_object_mut) else {
            continue;
        };
        let before = json_bytes(result);
        let mut removed = false;
        for key in ["aggregatedOutput", "stdout", "stderr", "output", "text"] {
            removed |= result.remove(key).is_some();
        }
        if !removed { continue; }
        result.insert("outputTruncated".into(), true.into());
        bytes = bytes - before + json_bytes(result);
    }
    bytes
}

/// Slice a cached parse into a page (shared by local and remote loaders).
///
/// `limit` counts visible rows. Async status notifications are folded into
/// `__agent_status__` rows the timeline hides, and they often arrive in runs
/// far longer than a page; slicing the raw array would hand back a page of
/// nothing but hidden rows and leave the conversation looking empty.
pub(super) fn page_from_cached(
    cached: &CachedSession,
    limit: Option<usize>,
    before_seq: Option<i64>,
) -> SessionPage {
    let limit = limit.unwrap_or(100).clamp(1, 500);
    let messages = &cached.parsed.messages;
    let end = before_seq.map_or(messages.len(), |before| {
        messages.partition_point(|m| m.seq < before)
    });
    let mut page = SessionPage {
        messages: Vec::new(),
        next_before: None,
        subagent_history: Vec::new(),
        latest_usage: None,
    };
    let envelope = json_bytes(&page);
    let mut start = end;
    let mut visible = 0;
    let mut sizes = Vec::new();
    let mut body = 0;
    for row in messages[..end].iter().rev() {
        let shown = row.role != "__agent_status__";
        if shown && visible == limit { break; }
        let size = json_bytes(&history_row(row)) + usize::from(start < end);
        let cursor = if start > 1 { json_bytes(&row.seq) } else { 4 };
        // The empty envelope includes the four bytes of a null cursor.
        if start < end && envelope - 4 + cursor + body + size > PAGE_BYTES_BUDGET {
            break;
        }
        start -= 1;
        body += size;
        sizes.push(size);
        visible += usize::from(shown);
    }

    loop {
        page.next_before = if start > 0 { messages.get(start).map(|m| m.seq) } else { None };
        page.latest_usage = if messages[start..end].iter().any(|m| m.usage.is_some()) {
            None
        } else {
            messages[..start].iter().rev().find_map(|m| m.usage.clone())
        };
        let mut base = body + json_bytes(&page);
        if base > PAGE_BYTES_BUDGET && page.latest_usage.is_some() {
            page.latest_usage = None;
            let without_usage = body + json_bytes(&page);
            // Preserve a normal usage sample alongside one oversized visible
            // row, as long as that row itself requires the exception.
            if without_usage > PAGE_BYTES_BUDGET && visible == 1 {
                page.latest_usage = messages[..start].iter().rev().find_map(|m| m.usage.clone());
            } else {
                base = without_usage;
            }
        }
        let budget = PAGE_BYTES_BUDGET.saturating_sub(base);
        let mut history = subagent_history_until(messages, &cached.fold, start);
        let bytes = history.iter().map(|row| json_bytes(&history_row(row))).sum::<usize>()
            + history.len().saturating_sub(1);
        let mut bytes = trim_previews(&mut history, bytes, budget);
        if bytes > budget && visible > 1 {
            // Make room for identities before having to discard any. Halve the
            // visible window to bound retries even for a very large fold.
            let keep = visible / 2;
            while visible > keep {
                visible -= usize::from(messages[start].role != "__agent_status__");
                body -= sizes.pop().unwrap();
                start += 1;
            }
            continue;
        }
        // Even metadata alone can exceed a frame. Retain its newest suffix;
        // the original rows remain reachable through the visible cursor.
        let mut skip = 0;
        while bytes > budget {
            bytes -= json_bytes(&history_row(&history[skip])) + usize::from(skip + 1 < history.len());
            skip += 1;
        }
        history.drain(..skip);
        page.subagent_history = history;
        page.messages = messages[start..end].to_vec();
        return page;
    }
}

/// Sync body of `load_session_page` (parsing multi-MB session files must not
/// run on the IPC main thread).
pub(in crate::history) fn load_session_page_blocking(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: bool,
) -> Result<SessionPage, String> {
    let path = session_file_path(db, engine, session_id)?;
    let (accepted_frames, accepted_signature) = db.accepted_internal_frames(engine, session_id)?;
    let cached = cached_session(
        engine,
        &path,
        &accepted_frames,
        &accepted_signature,
        force_reload,
    )?;
    Ok(page_from_cached(&cached, limit, before_seq))
}

/// Sync body of `load_remote_session_page`, once the remote transcript is
/// cached on this machine. A remote page must consult the same accepted-frame
/// table as a local one: `record_accepted_internal_frame` scopes an identity by
/// `(engine, session_id)` alone and never consults the `sessions` table, and a
/// turn run in a remote workspace goes through the same send path, so its
/// accepted frames are recorded exactly like a local session's. Parsing with an
/// empty set would re-reveal every frame the capture validator hid.
pub(super) fn remote_session_page_blocking(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    cache_path: &Path,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: bool,
) -> Result<SessionPage, String> {
    let (accepted_frames, accepted_signature) = db.accepted_internal_frames(engine, session_id)?;
    let cached = cached_session(
        engine,
        cache_path,
        &accepted_frames,
        &accepted_signature,
        force_reload,
    )?;
    Ok(page_from_cached(&cached, limit, before_seq))
}

/// Sync body of `load_all_session_messages` for a local transcript.
pub(super) fn load_all_session_messages_blocking(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    workspace: &str,
    expected_path: &str,
) -> Result<Vec<Message>, String> {
    let path = db
        .read()
        .query_row(
            "SELECT file_path FROM sessions WHERE engine=?1 AND session_id=?2 AND workspace_path=?3",
            rusqlite::params![engine, session_id, workspace],
            |row| row.get::<_, String>(0).map(PathBuf::from),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .filter(|path| path.to_str() == Some(expected_path) && !expected_path.is_empty())
        .ok_or_else(|| "export_source_mismatch".to_string())?;
    let (accepted_frames, _) = db.accepted_internal_frames(engine, session_id)?;
    if engine == "opencode" {
        let actual = crate::history::split_opencode_db_path(&path)
            .map(|(_, id)| id)
            .or_else(|| path.file_stem()?.to_str().map(str::to_owned));
        if actual.as_deref() != Some(session_id) {
            return Err("export_source_mismatch".into());
        }
        let mut messages =
            crate::history::extract::export_opencode_session(&path, &accepted_frames)?;
        crate::history::images::externalize_messages(&mut messages);
        return Ok(messages);
    }
    if engine == "agy" {
        return Ok(crate::history::agy::read_agy_session(&path, &accepted_frames, true)?.messages);
    }
    crate::history::extract::export_line_messages(
        engine,
        &path,
        &accepted_frames,
        session_id,
        |cwd| {
            // The scanner maps Pi's canonical cwd back to a trusted workspace alias.
            Ok(cwd == workspace
                || (engine == "pi"
                    && crate::workspace_extensions::trusted_pi_root(db, workspace, None)?
                        .as_deref()
                        == Some(Path::new(cwd))))
        },
    )
}

#[tauri::command]
pub async fn load_session_page(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: Option<bool>,
) -> Result<SessionPage, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        load_session_page_blocking(
            &db,
            &engine,
            &session_id,
            limit,
            before_seq,
            force_reload.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Resolve an image reference carried by a history page. `full = false`
/// returns a bounded thumbnail for the timeline; the lightbox asks for the
/// original only after the user clicks. Work runs off the IPC thread because
/// generating a thumbnail decodes the image.
#[tauri::command]
pub async fn load_session_image(reference: String, full: Option<bool>) -> Result<String, String> {
    let full = full.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || crate::history::images::load(&reference, full))
        .await
        .map_err(|e| e.to_string())?
}
