use super::{
    read_guard,
    stream::{read_line_classified, scan_streamed_line},
    visit_image_urls, BufReader, ClassifiedLine, File, HashMap, HashSet, Path, PathBuf,
    ReplaySegment, RolloutScan, Value, CONTEXTUAL_PREFIXES,
};

fn is_compaction(line: &Value) -> bool {
    line.get("type").and_then(Value::as_str) == Some("compacted")
        || line
            .get("payload")
            .and_then(|payload| payload.get("type"))
            .and_then(Value::as_str)
            == Some("compacted")
}

struct ReplayLine {
    segment: usize,
    offset: u64,
    user_turn: bool,
    compaction: bool,
    image_sizes: Vec<usize>,
}

/// Hold the recovery guard only for this segment. A later rollback may still
/// remove lines from an earlier segment in the same replay chain.
fn scan_segment(
    index: usize,
    segment: &ReplaySegment,
    lines: &mut Vec<ReplayLine>,
) -> Result<(u64, Option<String>), String> {
    let _guard = read_guard(&segment.path)?;
    let file = File::open(&segment.path)
        .map_err(|error| format!("open Codex rollout {}: {error}", segment.path.display()))?;
    let file_len = file
        .metadata()
        .map_err(|error| format!("stat Codex rollout {}: {error}", segment.path.display()))?
        .len();
    let len = segment.limit.unwrap_or(file_len).min(file_len);
    let mut reader = BufReader::new(
        file.try_clone()
            .map_err(|error| format!("clone Codex rollout reader: {error}"))?,
    );
    let mut owner = None;
    let mut offset = 0u64;
    while offset < len {
        let line_start = offset;
        let Some(classified) = read_line_classified(&mut reader, len - offset)
            .map_err(|error| format!("read Codex rollout {}: {error}", segment.path.display()))?
        else {
            break;
        };

        offset = offset.saturating_add(classified.len());
        match classified {
            ClassifiedLine::Small(line) => {
                let Ok(text) = std::str::from_utf8(&line) else {
                    continue;
                };
                let Ok(mut value) = serde_json::from_str::<Value>(text) else {
                    continue;
                };
                if owner.is_none() {
                    owner = line_owner(&value).map(str::to_string);
                }
                if line_rollback_turns(&value)
                    .is_some_and(|turns| apply_turn_rollback(lines, turns))
                {
                    continue;
                }
                let user_turn = is_user_turn_boundary(&value);
                let compaction = is_compaction(&value);
                let mut image_sizes = Vec::new();
                visit_image_urls(&mut value, &mut |url| image_sizes.push(url.len()));
                lines.push(ReplayLine {
                    segment: index,
                    offset: line_start,
                    user_turn,
                    compaction,
                    image_sizes,
                });
            }
            ClassifiedLine::Large { body_len, .. } => {
                let Ok(info) = scan_streamed_line(&segment.path, line_start, body_len) else {
                    continue;
                };
                if owner.is_none() {
                    owner = info.owner;
                }
                if info
                    .rollback_turns
                    .is_some_and(|turns| apply_turn_rollback(lines, turns))
                {
                    continue;
                }
                lines.push(ReplayLine {
                    segment: index,
                    offset: line_start,
                    user_turn: info.user_turn,
                    compaction: info.compaction,
                    image_sizes: info.images.iter().map(|span| span.chars).collect(),
                });
            }
        }
    }

    Ok((len, owner))
}

pub(super) fn scan_replay_segments(
    segments: &[ReplaySegment],
    current_owner: Option<&str>,
) -> Result<Vec<RolloutScan>, String> {
    let mut lines = Vec::new();
    let mut segment_meta = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        segment_meta.push(scan_segment(index, segment, &mut lines)?);
    }

    let active_start = lines.iter().rposition(|line| line.compaction).unwrap_or(0);
    let mut scans = segment_meta
        .into_iter()
        .enumerate()
        .map(|(index, (snapshot_len, owner))| {
            let writable = if index + 1 == segments.len() {
                current_owner.is_none() || owner.as_deref() == current_owner
            } else {
                current_owner.is_some() && owner.as_deref() == current_owner
            };
            RolloutScan {
                snapshot_len,
                writable,
                active_offsets: HashMap::new(),
                shared_end: 0,
                sizes: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    for line in lines.into_iter().skip(active_start) {
        if let Some(scan) = scans.get_mut(line.segment) {
            if !line.image_sizes.is_empty() {
                scan.active_offsets
                    .insert(line.offset, line.image_sizes.len());
            }
            scan.sizes.extend(line.image_sizes);
        }
    }
    Ok(scans)
}

/// A fork can point at a revert, which itself borrows another prefix. Seed
/// protection from other threads, then propagate through *all* our versions
/// (even abandoned ones). Own reverts without external readers stay writable.
pub(super) fn shared_history_ends(
    home: &Path,
    owner: &str,
) -> Result<HashMap<String, u64>, String> {
    use crate::engine::codex_usage::{rollout_header, visit_rollouts};
    let mut parents = HashMap::new();
    let mut pending = Vec::new();
    let mut ends = HashMap::<String, u64>::new();
    visit_rollouts(home, true, |path, thread, version| {
        let header = rollout_header(&path)
            .filter(|header| header.id == thread)
            .ok_or("unverified Codex history header")?;
        if thread == owner {
            if parents.insert(version, header.history_base).is_some() {
                return Err("ambiguous Codex rollout version".into());
            }
        } else if let Some(base) = header.history_base {
            pending.push(base);
        }
        Ok(())
    })?;
    while let Some(base) = pending.pop() {
        if base.end_byte_offset == 0 {
            continue;
        }
        let end = ends.entry(base.thread_id.clone()).or_default();
        *end = (*end).max(base.end_byte_offset);
        if let Some(Some(ancestor)) = parents.remove(&base.thread_id) {
            pending.push(ancestor);
        }
    }
    Ok(ends)
}

fn apply_turn_rollback(lines: &mut Vec<ReplayLine>, num_turns: usize) -> bool {
    if num_turns == 0 {
        return false;
    }
    let positions = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| line.user_turn.then_some(index))
        .collect::<Vec<_>>();
    let keep = positions.len().saturating_sub(num_turns);
    let cut = if keep == 0 {
        0
    } else {
        positions.get(keep).copied().unwrap_or(lines.len())
    };
    lines.truncate(cut);
    true
}

fn line_rollback_turns(value: &Value) -> Option<usize> {
    if value.get("type").and_then(Value::as_str) != Some("event_msg")
        || value.pointer("/payload/type").and_then(Value::as_str) != Some("thread_rolled_back")
    {
        return None;
    }
    value
        .pointer("/payload/num_turns")
        .and_then(Value::as_u64)
        .map(|turns| usize::try_from(turns).unwrap_or(usize::MAX))
}

fn line_owner(value: &Value) -> Option<&str> {
    if value.get("type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    value.pointer("/payload/id").and_then(Value::as_str)
}

pub(super) fn session_meta_id(path: &Path) -> Option<String> {
    Some(crate::engine::codex_usage::rollout_header(path)?.id)
}

fn is_user_turn_boundary(value: &Value) -> bool {
    if value.get("type").and_then(Value::as_str) != Some("response_item")
        || value.pointer("/payload/type").and_then(Value::as_str) != Some("message")
        || value.pointer("/payload/role").and_then(Value::as_str) != Some("user")
    {
        return false;
    }
    let content = value
        .pointer("/payload/content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    !content.iter().any(|item| {
        let text = item
            .get("text")
            .or_else(|| item.get("input_text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_start();
        CONTEXTUAL_PREFIXES.iter().any(|prefix| {
            text.get(..prefix.len())
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix))
        })
    })
}

/// Codex's revert keeps the thread id but creates a new rollout whose
/// `history_base` points at the immutable prefix it replays. Walk that chain so
/// the compressor sees exactly the history the resumed thread will send.
pub(super) fn replay_segments(home: &Path, selected: &Path) -> Result<Vec<ReplaySegment>, String> {
    let mut chain = Vec::new();
    let mut current = selected.to_path_buf();
    let mut limit = None;
    let mut seen = HashSet::new();
    loop {
        chain.push(ReplaySegment {
            path: current.clone(),
            limit,
        });
        if !seen.insert(current.clone()) {
            return Err("cycle in Codex history".into());
        }
        let Some((base_id, end_byte_offset)) = history_base(&current) else {
            break;
        };
        let base =
            find_rollout_by_id(home, &base_id).ok_or("missing or ambiguous Codex history base")?;
        if end_byte_offset == 0
            || end_byte_offset > base.metadata().map_err(|e| e.to_string())?.len()
        {
            return Err("invalid Codex history cutoff".into());
        }
        current = base;
        limit = Some(end_byte_offset);
    }
    chain.reverse();
    Ok(chain)
}

pub(super) fn history_base(path: &Path) -> Option<(String, u64)> {
    let base = crate::engine::codex_usage::rollout_header(path)?.history_base?;
    Some((base.thread_id, base.end_byte_offset))
}

pub(super) fn find_rollout_by_id(home: &Path, rollout_id: &str) -> Option<PathBuf> {
    let mut found = None;
    crate::engine::codex_usage::visit_rollouts(home, true, |path, thread, version| {
        if version == rollout_id {
            if found.is_some() || session_meta_id(&path).as_deref() != Some(&thread) {
                return Err("unverified or ambiguous Codex history base".into());
            }
            found = Some(path);
        }
        Ok(())
    })
    .ok()?;
    found
}

pub(super) fn codex_home_for_rollout(path: &Path) -> Option<PathBuf> {
    path.ancestors().skip(1).find_map(|ancestor| {
        matches!(
            ancestor.file_name().and_then(|name| name.to_str()),
            Some("sessions" | "archived_sessions")
        )
        .then(|| ancestor.parent().map(Path::to_path_buf))
        .flatten()
    })
}
