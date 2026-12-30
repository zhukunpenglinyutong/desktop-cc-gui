use super::{
    codex_home_for_rollout, journal, replay_segments, session_meta_id, shared_history_ends, File,
    HashSet, Path, PathBuf, ReplaySegment, Write,
};

pub(super) struct OriginalBackupWriter {
    keep_originals: bool,
    source: PathBuf,
    file: Option<File>,
    path: Option<PathBuf>,
}

#[derive(serde::Serialize)]
struct OriginalBackupEntry<'a> {
    source: &'a str,
    line: u64,
    image: usize,
    url: &'a str,
}

impl OriginalBackupWriter {
    pub(super) fn new(source: &Path, keep_originals: bool) -> Self {
        Self {
            keep_originals,
            source: source.to_path_buf(),
            file: None,
            path: None,
        }
    }

    fn ensure_file(&mut self) -> Result<&mut File, String> {
        if self.file.is_none() {
            let path = originals_backup_path(&self.source)?;
            let file = crate::history::edit::create_private_backup_file(&path)?;
            self.file = Some(file);
            self.path = Some(path);
        }
        self.file
            .as_mut()
            .ok_or_else(|| "image backup file is unavailable".to_string())
    }

    pub(super) fn write_one(&mut self, line: u64, image: usize, url: &str) -> Result<(), String> {
        if !self.keep_originals {
            return Ok(());
        }
        let source = self
            .source
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default()
            .into_owned();
        let file = self.ensure_file()?;
        serde_json::to_writer(
            &mut *file,
            &OriginalBackupEntry {
                source: &source,
                line,
                image,
                url,
            },
        )
        .map_err(|error| format!("encode image original backup: {error}"))?;
        file.write_all(b"\n")
            .map_err(|error| format!("write image original backup: {error}"))
    }

    pub(super) fn sync(&mut self) -> Result<(), String> {
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        file.sync_all()
            .map_err(|error| format!("flush image original backup: {error}"))?;
        #[cfg(unix)]
        if let Some(parent) = self.path.as_deref().and_then(Path::parent) {
            File::open(parent)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| format!("flush image backup directory: {error}"))?;
        }
        Ok(())
    }

    pub(super) fn discard(&mut self) {
        self.file = None;
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    pub(super) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

fn originals_backup_path(source: &Path) -> Result<PathBuf, String> {
    let name = source
        .file_name()
        .ok_or_else(|| "Codex rollout has no filename".to_string())?
        .to_string_lossy();
    Ok(source.with_file_name(format!(
        "{name}.ccgui-originals-{}",
        uuid::Uuid::new_v4().simple()
    )))
}

/// Image originals are sidecars created by this module. They stay until the
/// session is deleted, so later trims never lose images added after the first.
pub(in crate::history) fn original_backup_files(source: &Path) -> Vec<PathBuf> {
    if source.file_name().is_none() {
        return Vec::new();
    }
    let mut found = HashSet::new();
    let home = codex_home_for_rollout(source);
    let segments = home
        .as_deref()
        .and_then(|home| replay_segments(home, source).ok())
        .unwrap_or_else(|| {
            vec![ReplaySegment {
                path: source.to_path_buf(),
                limit: None,
            }]
        });
    let owner = session_meta_id(source);
    let prefixes = segments
        .iter()
        .enumerate()
        .filter(|(index, segment)| {
            *index + 1 == segments.len()
                || owner
                    .as_deref()
                    .is_some_and(|owner| session_meta_id(&segment.path).as_deref() == Some(owner))
        })
        .filter_map(|(_, segment)| {
            segment.path.file_name().map(|name| {
                (
                    segment.path.clone(),
                    format!("{}.ccgui-originals-", name.to_string_lossy()),
                )
            })
        })
        .collect::<Vec<_>>();
    for (path, prefix) in &prefixes {
        let pending = journal::pending_path(path);
        if pending.is_file() {
            found.insert(pending);
        }
        if let Some(parent) = path.parent() {
            collect_original_backups(parent, prefix, &mut found);
        }
    }
    // Codex's native archive moves only the rollout. Search both trees by the
    // stable rollout filename so sidecars for any replays remain discoverable.
    if let Some(home) = &home {
        for root in [home.join("sessions"), home.join("archived_sessions")] {
            for (_, prefix) in &prefixes {
                collect_original_backups(&root, prefix, &mut found);
            }
        }
    }
    // A detached prefix is owned by this thread, but another fork may
    // still reference it. If discovery is incomplete, keep the copy.
    if let (Some(home), Some(owner)) = (&home, &owner) {
        collect_detached_prefixes(home, owner, &prefixes, &mut found);
    }
    let mut paths = found.into_iter().collect::<Vec<_>>();
    paths.sort();
    paths
}

fn collect_detached_prefixes(
    home: &Path,
    owner: &str,
    prefixes: &[(PathBuf, String)],
    found: &mut HashSet<PathBuf>,
) {
    let dir = home
        .join("sessions")
        .join(crate::engine::codex_usage::REPLAY_DIR);

    if !prefixes.iter().any(|(path, _)| path.parent() == Some(&dir)) {
        return;
    }
    let Ok(shared) = shared_history_ends(home, owner) else {
        return;
    };
    for (path, _) in prefixes {
        if path.parent() == Some(&dir)
            && crate::engine::codex_usage::rollout_id_from_path(path, owner)
                .is_some_and(|id| !shared.contains_key(&id))
        {
            found.insert(path.clone());
        }
    }
}

fn collect_original_backups(root: &Path, prefix: &str, found: &mut HashSet<PathBuf>) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() && !file_type.is_symlink() {
                stack.push(entry.path());
            } else if file_type.is_file() && entry.file_name().to_string_lossy().starts_with(prefix)
            {
                found.insert(entry.path());
            }
        }
    }
}
