use super::{fail, is_plain_dir, CreateFailure, WorktreeCreateArgs};
use parking_lot::Mutex;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

// A failed DB insert is the *only* resumable stage. Keep bounded recovery
// evidence for the lifetime of the sidebar task. After restart, discovery
// still lets the user explicitly attach an existing checkout.
#[derive(PartialEq)]
pub(super) struct Registration {
    args: WorktreeCreateArgs,
    gitdir: PathBuf,
    gitfile_modified: std::time::SystemTime,
    head: git2::Oid,
}

static UNREGISTERED: Mutex<VecDeque<Registration>> = Mutex::new(VecDeque::new());

impl Registration {
    fn capture(args: &WorktreeCreateArgs) -> Option<Self> {
        let path = Path::new(&args.worktree_path);
        let gitfile = path.join(".git").symlink_metadata().ok()?;
        if !gitfile.is_file() || !is_plain_dir(path) {
            return None;
        }
        let gitfile_modified = gitfile.modified().ok()?;
        let repo = git2::Repository::open(path).ok()?;
        let gitdir = repo.path().canonicalize().ok()?;
        let head = repo.refname_to_id("HEAD").ok()?;
        Some(Self {
            args: args.clone(),
            gitdir,
            gitfile_modified,
            head,
        })
    }

    fn remember(self) {
        let mut pending = UNREGISTERED.lock();
        pending.retain(|item| item.args.worktree_path != self.args.worktree_path);
        if pending.len() >= 64 {
            pending.pop_front();
        }
        pending.push_back(self);
    }
}

impl Registration {
    pub(super) fn pending(args: &WorktreeCreateArgs) -> Option<Self> {
        if !UNREGISTERED.lock().iter().any(|item| item.args == *args) {
            return None;
        }
        Self::capture(args).filter(|record| UNREGISTERED.lock().contains(record))
    }
}

fn worktree_metadata(args: &WorktreeCreateArgs, head: git2::Oid) -> serde_json::Value {
    let mut meta = serde_json::Map::new();
    meta.insert("branch".into(), args.branch.clone().into());
    if let Some(base) = &args.base_ref {
        meta.insert("baseRef".into(), base.clone().into());
    }
    if let Some(number) = args.pr_number {
        meta.insert("prNumber".into(), number.into());
    } else {
        meta.insert("baseCommit".into(), head.to_string().into());
    }
    if let Some(title) = &args.pr_title {
        meta.insert("prTitle".into(), title.clone().into());
    }
    if let Some(url) = &args.pr_url {
        meta.insert("prUrl".into(), url.clone().into());
    }
    serde_json::json!({ "worktree": serde_json::Value::Object(meta) })
}

pub(super) fn register(
    db: &crate::db::Db,
    args: &WorktreeCreateArgs,
    recovery: Option<&Registration>,
) -> Result<(), CreateFailure> {
    let registration =
        Registration::capture(args).ok_or_else(|| fail("register_failed", "WORKTREE_CHANGED"))?;
    if recovery.is_some_and(|original| original != &registration) {
        return Err(fail("register_failed", "WORKTREE_CHANGED"));
    }
    let meta = worktree_metadata(args, registration.head);
    if let Err(error) = crate::history::reader::attach_worktree(
        db,
        &args.worktree_path,
        Some(meta),
        args.parent_workspace_id.clone(),
    ) {
        registration.remember();
        return Err(fail("register_failed", error));
    }
    UNREGISTERED
        .lock()
        .retain(|item| item.args.worktree_path != args.worktree_path);
    Ok(())
}
