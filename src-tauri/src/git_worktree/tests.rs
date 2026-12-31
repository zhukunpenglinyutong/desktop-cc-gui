use super::*;

async fn strict_removal_status(
    repo: String,
    target: String,
) -> Result<super::removal::RemovalStatus, String> {
    let RemovalReview::Complete(status) = git_worktree_removal_status(repo, target, None).await?
    else {
        panic!("legacy callers must never receive a partial status");
    };
    Ok(status)
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("ccgui-next-git-worktree-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn commit_file(repo: &git2::Repository, root: &Path, name: &str, content: &str) -> git2::Oid {
    std::fs::write(root.join(name), content).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new(name)).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("test", "t@e.st").unwrap();
    let parent = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
    let parents: Vec<&git2::Commit> = parent.iter().collect();
    repo.commit(Some("HEAD"), &sig, &sig, name, &tree, &parents)
        .unwrap()
}

fn init_repo(dir: &Path) -> git2::Repository {
    let repo = git2::Repository::init(dir).unwrap();
    commit_file(&repo, dir, "init.txt", "one\n");
    repo
}

fn create_args(repo: &Path, branch: &str, target: &Path) -> WorktreeCreateArgs {
    WorktreeCreateArgs {
        repo_path: repo.to_string_lossy().into_owned(),
        parent_workspace_id: "pw".to_string(),
        branch: branch.to_string(),
        worktree_path: target.to_string_lossy().into_owned(),
        base_ref: Some("master".to_string()),
        pr_number: None,
        pr_title: None,
        pr_url: None,
        existing_branch: false,
    }
}

fn cancel_handle() -> Arc<CreationCancel> {
    Arc::new(CreationCancel {
        cancelled: AtomicBool::new(false),
        notify: Notify::new(),
    })
}

mod attach;
mod creation;
mod parsing;
mod recovery;
mod removal;
