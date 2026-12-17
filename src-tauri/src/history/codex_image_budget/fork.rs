//! Copy-on-write for an oversized inherited history. Codex resolves a
//! history_base by rollout UUID. A private version uses the native revert
//! naming convention, without registering a second thread or editing SQLite.
//! Only the child's existing link changes, after every file has been synced.

use super::*;
use crate::engine::codex_usage::{rollout_id_from_path, rollout_path_for_rewrite, REPLAY_DIR};
use serde::Deserialize;

#[derive(Deserialize)]
struct Record<'a> {
    #[serde(borrow)]
    payload: Identity<'a>,
}

#[derive(Deserialize)]
struct Identity<'a> {
    id: &'a str,
    #[serde(borrow)]
    session_id: Option<&'a str>,
    #[serde(borrow)]
    history_base: Option<Link<'a>>,
}

#[derive(Deserialize)]
struct Link<'a> {
    thread_id: &'a str,
    end_byte_offset: u64,
}

struct Redirect {
    old: String,
    new: String,
    end: u64,
}

// Borrow the exact JSON string slices. A UUID may also occur in the user's
// text or forked_from_id. Replacing by value would corrupt those fields.
fn copy_segment(
    segment: &ReplaySegment,
    dest: &mut File,
    length: u64,
    owner: &str,
    redirect: Option<&Redirect>,
) -> Result<String, String> {
    let file = File::open(&segment.path).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(file.take(length));
    let mut header = Vec::new();
    // A bounded header is needed only when editing the link. Oversized ones
    // remain protected by the streaming header reader during discovery.
    (&mut reader)
        .take(1024 * 1024)
        .read_until(b'\n', &mut header)
        .map_err(|e| e.to_string())?;
    if !header.ends_with(b"\n") {
        return Err("incomplete Codex fork header".into());
    }
    let identity = serde_json::from_slice::<Record>(&header)
        .map_err(|_| "invalid Codex fork header")?
        .payload;
    let version =
        rollout_id_from_path(&segment.path, identity.id).ok_or("unexpected Codex fork owner")?;
    let mut edits = Vec::new();
    let mut replace = |old: &str, new: &'_ str| -> Result<(), String> {
        if old.len() != 36 || new.len() != 36 {
            return Err("invalid fork UUID length".into());
        }
        let start = old.as_ptr() as usize - header.as_ptr() as usize;
        edits.push((start, new.to_owned()));
        Ok(())
    };
    if segment.limit.is_some() {
        replace(identity.id, owner)?;
        if let Some(session) = identity.session_id.filter(|id| *id == identity.id) {
            replace(session, owner)?;
        }
    } else if identity.id != owner {
        return Err("Codex fork owner changed".into());
    }
    match (identity.history_base, redirect) {
        (None, None) => {}
        (Some(link), Some(base))
            if link.thread_id == base.old && link.end_byte_offset == base.end =>
        {
            replace(link.thread_id, &base.new)?;
        }
        _ => return Err("Codex fork lineage changed".into()),
    }
    for (offset, id) in edits {
        header[offset..offset + id.len()].copy_from_slice(id.as_bytes());
    }
    dest.write_all(&header).map_err(|e| e.to_string())?;
    let copied = std::io::copy(&mut reader, dest).map_err(|e| e.to_string())?;
    if header.len() as u64 + copied != length {
        return Err("truncated Codex fork prefix".into());
    }
    Ok(version)
}

#[derive(Default)]
struct Pending(Vec<PathBuf>);

impl Drop for Pending {
    fn drop(&mut self) {
        for path in &self.0 {
            if let Err(e) = std::fs::remove_file(path) {
                eprintln!("[codex-image-budget] discard unpublished prefix: {e}");
            }
        }
    }
}

pub(super) fn shrink_inherited(
    home: &Path,
    owner: &str,
    segments: &[ReplaySegment],
    scans: &[RolloutScan],
    budget: ImageBudget,
    compress_before: usize,
    excess: usize,
) -> Result<(usize, usize), String> {
    let inherited = scans.iter().take_while(|s| !s.writable).count();
    // Only detach a leaf. A descendant that reads this header must continue
    // to resolve its original ancestry. Never edit a historical revert link.
    if inherited == 0 || inherited + 1 != segments.len() || scans[inherited].shared_end != 0 {
        return Ok((0, 0));
    }
    let child = &segments[inherited];
    let sizes: Vec<_> = scans[..inherited]
        .iter()
        .flat_map(|s| s.sizes.iter().copied())
        .collect();
    let end = compress_before.min(sizes.len());
    if end == 0 || sizes[..end].iter().sum::<usize>() <= excess {
        return Ok((0, 0));
    }
    let original = child.path.metadata().map_err(|e| e.to_string())?;
    let target = image_target(&sizes, 0, end, excess);
    let dir = home.join("sessions").join(REPLAY_DIR);
    match std::fs::create_dir(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("create private Codex replay directory: {e}")),
    }
    let mut pending = Pending::default();
    let mut redirect = None;
    let mut saved = 0;
    let mut changed = 0;
    let mut start = 0;
    for (segment, scan) in segments.iter().zip(scans).take(inherited) {
        let name = segment
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("invalid rollout filename")?;
        let prefix = name.get(..28).ok_or("invalid rollout timestamp")?;
        let new = uuid::Uuid::new_v4().to_string();
        let path = dir.join(format!("{prefix}{owner}_{new}.jsonl"));
        let mut dest = crate::history::edit::create_private_backup_file(&path)?;
        pending.0.push(path.clone());
        let old = copy_segment(
            segment,
            &mut dest,
            scan.snapshot_len,
            owner,
            redirect.as_ref(),
        )?;
        dest.sync_all().map_err(|e| e.to_string())?;
        drop(dest);
        // Originals stay in the unmodified parent. Do not back up copies.
        if let Some(outcome) = rewrite_pass_window(
            &path,
            scan,
            budget,
            MAX_PENDING_REWRITE_BYTES,
            start,
            end,
            &mut saved,
            excess,
            target,
            false,
        )? {
            changed += outcome.compressed;
        }
        start += scan.sizes.len();
        redirect = Some(Redirect {
            old,
            new,
            end: scan.snapshot_len,
        });
    }
    if saved < excess {
        return Ok((0, 0));
    }
    #[cfg(unix)]
    File::open(&dir)
        .and_then(|d| d.sync_all())
        .map_err(|e| e.to_string())?;
    let version = rollout_id_from_path(&child.path, owner).ok_or("invalid fork version")?;
    crate::history::edit::stage_existing(&child.path, &original, None, |dest| {
        copy_segment(child, dest, original.len(), owner, redirect.as_ref())?;
        if rollout_path_for_rewrite(home, owner).as_ref() != Some(&child.path)
            || shared_history_ends(home, owner)?.contains_key(&version)
        {
            return Err("Codex fork changed or became shared".into());
        }
        Ok(())
    })?;
    pending.0.clear();
    Ok((saved, changed))
}
