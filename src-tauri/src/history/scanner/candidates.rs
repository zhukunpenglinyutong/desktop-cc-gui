//! Candidate discovery, workspace aliases and the stat signature for the current scan.

use super::Candidate;
use crate::history::discovery::{
    codebuddy_transcripts, codex_candidates, discover_agy, discover_claude, discover_codebuddy_in,
    discover_grok, discover_kimi, discover_minimax, discover_opencode, discover_qoder,
    dsh_candidates, pi_family_candidates,
};
use crate::history::{stat_signature, SessionFile};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::PathBuf;

pub(super) struct ScanInput {
    pub candidates: Vec<Candidate>,
    pub stats: Vec<Option<(i64, i64)>>,
    pub workspaces: Vec<String>,
    pub pi_aliases: std::collections::BTreeMap<String, String>,
    pub accepted: crate::db::AcceptedFrameIndex,
}

pub(super) fn preflight(db: &crate::db::Db) -> Result<(ScanInput, String), String> {
    let workspaces = db.workspace_paths()?;
    let candidates = gather_candidates(&workspaces, db)?;
    let (accepted, mut accepted_signature) = db.accepted_internal_frame_index()?;
    let mut pi_aliases = std::collections::BTreeMap::new();
    if candidates.iter().any(|c| c.engine == "pi") {
        pi_aliases = crate::workspace_extensions::pi_aliases(db)?;
        pi_aliases.retain(|root, _| !workspaces.contains(root));
        if !pi_aliases.is_empty() {
            // A newly trusted link can make an unchanged transcript visible.
            accepted_signature
                .push_str(&serde_json::to_string(&pi_aliases).map_err(|e| e.to_string())?);
        }
    }
    let (stats, signature) = stat_all(&workspaces, &candidates, &accepted_signature);

    Ok((
        ScanInput {
            candidates,
            stats,
            workspaces,
            pi_aliases,
            accepted,
        },
        signature,
    ))
}

// The first owner discovered for a transcript wins. Windows AGY resolves
// ownership across workspaces, while the other engines enumerate per root.
fn collect_identified(
    candidates: &mut Vec<Candidate>,
    seen_paths: &mut HashSet<PathBuf>,
    files: impl IntoIterator<Item = SessionFile>,
) {
    for file in files {
        if seen_paths.insert(file.file_path.clone()) {
            candidates.push(Candidate {
                engine: file.engine,
                path: file.file_path,
                known_id: Some(file.session_id),
                known_workspace: Some(file.workspace_path),
            });
        }
    }
}

/// Enumerate every candidate session file (filename/index engines use no content).
pub(super) fn gather_candidates(
    workspaces: &[String],
    db: &crate::db::Db,
) -> Result<Vec<Candidate>, String> {
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut seen_paths = HashSet::new();
    // CodeBuddy project dirs are CLI-private, so attribution needs each
    // transcript's recorded cwd. Its bounded cache reads only new/changed heads,
    // once per file rather than once per workspace.
    let codebuddy = codebuddy_transcripts();
    let deleted = crate::history::opencode_db::deleted_copies(db)?;
    #[cfg(windows)]
    {
        let roots: Vec<_> = workspaces.iter().map(PathBuf::from).collect();
        let mut files = discover_agy(&roots, db)?;
        files.sort_unstable_by(|a, b| a.session_id.cmp(&b.session_id));
        collect_identified(&mut candidates, &mut seen_paths, files);
    }
    for workspace_path in workspaces {
        let workspace = PathBuf::from(workspace_path);
        // Filename/index-keyed engines identify cheaply per workspace.
        #[cfg(not(windows))]
        let agy = discover_agy(std::slice::from_ref(&workspace));
        #[cfg(windows)]
        let agy = std::iter::empty();
        let files = discover_claude(&workspace)
            .into_iter()
            .chain(discover_kimi(&workspace))
            .chain(discover_grok(&workspace))
            .chain(agy)
            .chain(discover_minimax(&workspace))
            .chain(discover_qoder(
                &workspace,
                crate::engine::qoder::QoderDistribution::Global,
            ))
            .chain(discover_qoder(
                &workspace,
                crate::engine::qoder::QoderDistribution::Cn,
            ))
            .chain(discover_opencode(&workspace, &deleted))
            .chain(discover_codebuddy_in(&codebuddy, &workspace));
        collect_identified(&mut candidates, &mut seen_paths, files);
    }
    // Head-keyed engines: enumerate once, attribute by content on change.
    for (engine, paths) in [
        ("codex", codex_candidates()),
        ("pi", pi_family_candidates(".pi")),
        ("omp", pi_family_candidates(".omp")),
        ("dsh", dsh_candidates()),
    ] {
        for path in paths {
            if seen_paths.insert(path.clone()) {
                candidates.push(Candidate {
                    engine,
                    path,
                    known_id: None,
                    known_workspace: None,
                });
            }
        }
    }
    Ok(candidates)
}

/// Stat every candidate and fold (path, size, mtime) into one signature. The
/// recorded accepted-frame table signature folds in too: recording a new frame
/// identity changes derived history without touching any session file, and a
/// matching global signature would otherwise skip the scan entirely.
pub(super) fn stat_all(
    workspaces: &[String],
    candidates: &[Candidate],
    accepted_signature: &str,
) -> (Vec<Option<(i64, i64)>>, String) {
    let mut signature_hasher = Sha256::new();
    signature_hasher.update(format!("v{}|", crate::db::CACHE_VERSION).as_bytes());
    signature_hasher.update(accepted_signature.as_bytes());
    signature_hasher.update(b"codex_home=");
    signature_hasher.update(crate::engine::codex_home().to_string_lossy().as_bytes());
    signature_hasher.update(b"|");
    for w in workspaces {
        signature_hasher.update(w.as_bytes());
        signature_hasher.update(b"|");
    }
    let mut stats: Vec<Option<(i64, i64)>> = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let sig = stat_signature(&cand.path);
        if let Some((size, mtime_ms)) = sig {
            signature_hasher.update(cand.path.to_string_lossy().as_bytes());
            signature_hasher.update(size.to_le_bytes());
            signature_hasher.update(mtime_ms.to_le_bytes());
        }
        #[cfg(windows)]
        if cand.engine == "agy" {
            // A changed owner must invalidate the scan even when the DB has
            // the same path, size and mtime (including after upgrading).
            if let Some(workspace) = &cand.known_workspace {
                signature_hasher.update(b"|agy_workspace=");
                signature_hasher.update(workspace.as_bytes());
                signature_hasher.update(b"|");
            }
        }
        if cand.engine == "claude" {
            signature_hasher
                .update(crate::history::claude_sessions::title_signature(&cand.path).as_bytes());
        }
        stats.push(sig);
    }
    (stats, format!("{:x}", signature_hasher.finalize()))
}
