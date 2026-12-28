use super::{same_or_child, SessionFile};
use std::path::{Path, PathBuf};

/// Match Windows drive/UNC paths as recorded by the CLI, the directory
/// picker and the grant dialog, without probing paths that may be offline.
pub(crate) fn agy_path_key(path: &Path) -> PathBuf {
    let path = path.to_string_lossy().replace('\\', "/").to_lowercase();
    if let Some(unc) = path.strip_prefix("//?/unc/") {
        return PathBuf::from(format!("//{unc}"));
    }
    PathBuf::from(path.strip_prefix("//?/").unwrap_or(&path))
}

#[derive(Default)]
struct AgyWorkspaces {
    launched: std::collections::HashMap<String, PathBuf>,
    indexed: std::collections::HashMap<String, (PathBuf, i64)>,
    granted: std::collections::HashSet<PathBuf>,
    revoked: std::collections::HashMap<PathBuf, i64>,
}

#[cfg(any(windows, test))]
fn agy_hints<K: Eq + std::hash::Hash, V>(
    conn: &rusqlite::Connection,
    sql: &str,
    decode: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<(K, V)>,
) -> Result<std::collections::HashMap<K, V>, String> {
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
    let mut hints = std::collections::HashMap::new();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        match decode(row) {
            Ok((key, value)) => {
                hints.insert(key, value);
            }
            Err(e) => eprintln!("[scanner] skipping undecodable AGY workspace hint: {e}"),
        }
    }
    Ok(hints)
}

impl AgyWorkspaces {
    #[cfg(any(windows, test))]
    fn load(db: &crate::db::Db) -> Result<Self, String> {
        let granted = db
            .granted_roots()?
            .iter()
            .map(|p| agy_path_key(p.as_ref()))
            .collect();
        let conn = db.read();
        Ok(Self {
            launched: agy_hints(
                &conn,
                "SELECT session_id, workspace_path FROM session_workspaces WHERE engine='agy'",
                |r| Ok((r.get(0)?, PathBuf::from(r.get::<_, String>(1)?))),
            )?,
            indexed: agy_hints(
                &conn,
                "SELECT session_id, workspace_path, COALESCE(created_at, file_mtime_ms)
                 FROM sessions WHERE engine='agy'",
                |r| {
                    Ok((
                        r.get(0)?,
                        (agy_path_key(r.get::<_, String>(1)?.as_ref()), r.get(2)?),
                    ))
                },
            )?,
            revoked: agy_hints(
                &conn,
                "SELECT path, agy_revoked_at FROM workspaces WHERE agy_revoked_at IS NOT NULL",
                |r| Ok((agy_path_key(r.get::<_, String>(0)?.as_ref()), r.get(1)?)),
            )?,
            granted,
        })
    }

    // A grant is mutable and may also be a registered project. Never use it
    // to displace a direct match for the indexed workspace. An ancestor-only
    // match can still be corrected by a unique project in the summary.
    fn summary_owner<'a>(
        &self,
        id: &str,
        paths: impl Iterator<Item = PathBuf>,
        owner: impl Fn(&Path) -> Option<&'a PathBuf>,
    ) -> Option<&'a PathBuf> {
        let mut first = None;
        let mut previous = None;
        let mut primary = None;
        let mut direct = false;
        let mut ambiguous = false;
        let mut first_direct = None;
        let indexed = self.indexed.get(id);
        for path in paths {
            let Some(workspace) = owner(&path) else {
                continue;
            };
            first.get_or_insert(workspace);
            let path_key = agy_path_key(&path);
            let workspace_key = agy_path_key(workspace);
            let exact = path_key == workspace_key;
            if exact {
                first_direct.get_or_insert(workspace);
            }
            if indexed.is_some_and(|(old, _)| *old == workspace_key) {
                if exact {
                    return Some(workspace);
                }
                previous = Some(workspace);
            }
            // Revoking a formerly granted project is not new evidence of
            // ownership. This affects only sessions predating the revocation.
            let extra = self.granted.contains(&path_key)
                || indexed.is_some_and(|(_, created)| {
                    self.revoked
                        .get(&path_key)
                        .is_some_and(|revoked| created <= revoked)
                });
            if !extra {
                ambiguous |= primary.is_some_and(|other| other != workspace);
                direct |= exact;
                primary = Some(workspace);
            }
        }
        if ambiguous {
            previous.or(first)
        } else if direct {
            primary
        } else {
            // Two ancestor matches remain equally weak after a grant is revoked.
            previous.or(first_direct).or(primary).or(first)
        }
    }
}

#[cfg(windows)]
pub(in crate::history) fn discover_agy(
    workspaces: &[PathBuf],
    db: &crate::db::Db,
) -> Result<Vec<SessionFile>, String> {
    let hints = AgyWorkspaces::load(db)?;
    Ok(discover_agy_in(
        &crate::engine::agy::agy_home(),
        workspaces,
        Some(&hints),
    ))
}

#[cfg(not(windows))]
pub(in crate::history) fn discover_agy(workspaces: &[PathBuf]) -> Vec<SessionFile> {
    discover_agy_in(&crate::engine::agy::agy_home(), workspaces, None)
}

/// Antigravity conversations live under `~/.gemini/antigravity-cli/` as
/// sqlite files, indexed by `conversation_summaries.db` (`workspace_uris`).
fn discover_agy_in(
    home: &Path,
    workspaces: &[PathBuf],
    hints: Option<&AgyWorkspaces>,
) -> Vec<SessionFile> {
    let windows_roots = hints.map(|_| {
        workspaces
            .iter()
            .map(|root| (agy_path_key(root), root))
            .collect::<Vec<_>>()
    });
    let owner = |path: &Path| {
        if let Some(roots) = &windows_roots {
            let key = agy_path_key(path);
            return roots
                .iter()
                .filter(|(root, _)| key.starts_with(root))
                .max_by_key(|(root, _)| root.components().count())
                .map(|(_, root)| *root);
        }
        workspaces
            .iter()
            .filter(|workspace| same_or_child(path, workspace))
            .max_by_key(|workspace| workspace.components().count())
    };
    let conv_dir = home.join("conversations");
    let mut by_id = std::collections::HashMap::<String, &PathBuf>::new();

    add_summary_owners(home, hints, owner, &mut by_id);
    add_cached_owners(home, hints.is_some(), owner, &mut by_id);

    // Creation can precede the first summary. The latest-id cache may have
    // advanced already, so the binding is also a source of candidates.
    if let (Some(hints), Some(roots)) = (hints, &windows_roots) {
        for (id, launched) in &hints.launched {
            let key = agy_path_key(launched);
            if let Some((_, workspace)) = roots
                .iter()
                .filter(|(root, _)| *root == key)
                .max_by_key(|(_, root)| *root == launched)
            {
                by_id.insert(id.clone(), workspace);
            }
        }
    }

    by_id
        .into_iter()
        .filter_map(|(session_id, workspace)| {
            // Native IDs from the CLI must name a single file inside conversations/.
            if hints.is_some() {
                crate::history::edit::validate_session_id(&session_id).ok()?;
            }
            let file_path = conv_dir.join(format!("{session_id}.db"));
            file_path.is_file().then(|| SessionFile {
                engine: "agy",
                session_id,
                workspace_path: workspace.to_string_lossy().into_owned(),
                file_path,
            })
        })
        .collect()
}

// A missing or unreadable summary database must not suppress the cache or launch hints.
fn add_summary_owners<'a>(
    home: &Path,
    hints: Option<&AgyWorkspaces>,
    owner: impl Fn(&Path) -> Option<&'a PathBuf> + Copy,
    by_id: &mut std::collections::HashMap<String, &'a PathBuf>,
) {
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        home.join("conversation_summaries.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return;
    };
    let Ok(mut stmt) =
        conn.prepare("SELECT conversation_id, workspace_uris FROM conversation_summaries")
    else {
        return;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return;
    };
    for row in rows.flatten() {
        let (id, uris) = row;
        if id.trim().is_empty() {
            continue;
        }
        let Ok(uris) = serde_json::from_str::<Vec<String>>(&uris) else {
            continue;
        };
        let paths = uris.iter().filter_map(|uri| file_uri_path(uri));
        let workspace = match hints {
            Some(hints) => hints.summary_owner(&id, paths, owner),
            None => paths.filter_map(|path| owner(&path)).next(),
        };
        if let Some(workspace) = workspace {
            by_id.entry(id).or_insert(workspace);
        }
    }
}

fn add_cached_owners<'a>(
    home: &Path,
    prefer_cache: bool,
    owner: impl Fn(&Path) -> Option<&'a PathBuf>,
    by_id: &mut std::collections::HashMap<String, &'a PathBuf>,
) {
    let Ok(text) = std::fs::read_to_string(home.join("cache").join("last_conversations.json"))
    else {
        return;
    };
    let Ok(map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&text) else {
        return;
    };
    for (cwd, id) in map {
        let Some(id) = id.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if let Some(workspace) = owner(Path::new(&cwd)) {
            // The cached cwd identifies where the CLI ran. Summary URIs
            // can also include directories granted through --add-dir.
            if prefer_cache {
                by_id.insert(id.to_string(), workspace);
            } else {
                by_id.entry(id.to_string()).or_insert(workspace);
            }
        }
    }
}

fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let decoded = percent_decode_path(rest);
    #[cfg(windows)]
    if matches!(decoded.as_bytes(), [b'/', drive, b':', b'/', ..] if drive.is_ascii_alphabetic()) {
        return Some(PathBuf::from(&decoded[1..]));
    }
    Some(PathBuf::from(decoded))
}

fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
