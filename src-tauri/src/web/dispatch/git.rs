use super::Route::Git;
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitDiffArgs {
    path: String,
    file: String,
    staged: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitFilesArgs {
    path: String,
    files: Vec<String>,
}

#[derive(Deserialize)]
struct GitTreeArgs {
    levels: Vec<crate::git::GitTreeLevel>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitCommitArgs {
    path: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitCheckoutArgs {
    path: String,
    branch: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitCreateBranchArgs {
    path: String,
    name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Status,
    RepositorySummaries,
    WorkspaceOwners,
    FileColors,
    TreeStatus,
    Diff,
    DiffImages,
    Stage,
    Unstage,
    Discard,
    Commit,
    Push,
    Pull,
    Branches,
    Checkout,
    CreateBranch,
    Init,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("git_status", Git(Action::Status)),
    ("git_repository_summaries", Git(Action::RepositorySummaries)),
    ("git_workspace_owners", Git(Action::WorkspaceOwners)),
    ("git_file_colors", Git(Action::FileColors)),
    ("git_tree_status", Git(Action::TreeStatus)),
    ("git_diff", Git(Action::Diff)),
    ("git_diff_images", Git(Action::DiffImages)),
    ("git_stage", Git(Action::Stage)),
    ("git_unstage", Git(Action::Unstage)),
    ("git_discard", Git(Action::Discard)),
    ("git_commit", Git(Action::Commit)),
    ("git_push", Git(Action::Push)),
    ("git_pull", Git(Action::Pull)),
    ("git_branches", Git(Action::Branches)),
    ("git_checkout", Git(Action::Checkout)),
    ("git_create_branch", Git(Action::CreateBranch)),
    ("git_init", Git(Action::Init)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // git
        Action::Status => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::git::git_status(a.path).await)
        }
        Action::RepositorySummaries => {
            let a: PathsArgs = parse_args(&raw)?;
            ser(Ok(crate::git::git_repository_summaries(a.paths).await))
        }
        Action::WorkspaceOwners => {
            let a: PathsArgs = parse_args(&raw)?;
            ser(Ok(crate::git::git_workspace_owners(a.paths).await))
        }
        Action::FileColors => {
            let a: GitFilesArgs = parse_args(&raw)?;
            ser(crate::git::git_file_colors(a.path, a.files).await)
        }
        Action::TreeStatus => {
            let a: GitTreeArgs = parse_args(&raw)?;
            ser(crate::git::git_tree_status(a.levels).await)
        }
        Action::Diff => {
            let a: GitDiffArgs = parse_args(&raw)?;
            ser(crate::git::git_diff(a.path, a.file, a.staged).await)
        }
        Action::DiffImages => {
            let a: GitDiffArgs = parse_args(&raw)?;
            ser(crate::git::git_diff_images(a.path, a.file, a.staged).await)
        }
        Action::Stage => {
            let a: GitFilesArgs = parse_args(&raw)?;
            ser(crate::git::git_stage(a.path, a.files).await)
        }
        Action::Unstage => {
            let a: GitFilesArgs = parse_args(&raw)?;
            ser(crate::git::git_unstage(a.path, a.files).await)
        }
        // Same shared changes panel as the desktop, so the remote client's
        // 「撤销更改」 must route too (it falls through to unknown otherwise).
        Action::Discard => {
            let a: GitFilesArgs = parse_args(&raw)?;
            ser(crate::git::git_discard(a.path, a.files).await)
        }
        Action::Commit => {
            let a: GitCommitArgs = parse_args(&raw)?;
            ser(crate::git::git_commit(a.path, a.message).await)
        }
        Action::Push => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::git::git_push(a.path).await)
        }
        Action::Pull => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::git::git_pull(a.path).await)
        }
        Action::Branches => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::git::git_branches(a.path).await)
        }
        Action::Checkout => {
            let a: GitCheckoutArgs = parse_args(&raw)?;
            ser(crate::git::git_checkout(a.path, a.branch).await)
        }
        Action::CreateBranch => {
            let a: GitCreateBranchArgs = parse_args(&raw)?;
            ser(crate::git::git_create_branch(a.path, a.name).await)
        }
        Action::Init => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::git::git_init(app.state(), a.path))
        }
    }
}
