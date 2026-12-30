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
    expected: Option<crate::git::GitCommitExpectation>,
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

routes! {
    Git(app) async;

    // git
    git_status(a: PathArgs) => ser(crate::git::git_status(a.path).await),
    git_repository_summaries(a: PathsArgs) =>
        ser(Ok(crate::git::git_repository_summaries(a.paths).await)),
    git_workspace_owners(a: PathsArgs) => ser(Ok(crate::git::git_workspace_owners(a.paths).await)),
    git_file_colors(a: GitFilesArgs) => ser(crate::git::git_file_colors(a.path, a.files).await),
    git_tree_status(a: GitTreeArgs) => ser(crate::git::git_tree_status(a.levels).await),
    git_diff(a: GitDiffArgs) => ser(crate::git::git_diff(a.path, a.file, a.staged).await),
    git_diff_images(a: GitDiffArgs) =>
        ser(crate::git::git_diff_images(a.path, a.file, a.staged).await),
    git_stage(a: GitFilesArgs) => ser(crate::git::git_stage(a.path, a.files).await),
    git_unstage(a: GitFilesArgs) => ser(crate::git::git_unstage(a.path, a.files).await),
    // Same shared changes panel as the desktop, so the remote client's
    // 「撤销更改」 must route too (it falls through to unknown otherwise).
    git_discard(a: GitFilesArgs) => ser(crate::git::git_discard(a.path, a.files).await),
    git_commit(a: GitCommitArgs) => ser(crate::git::git_commit(a.path, a.message, a.expected).await),
    git_push(a: PathArgs) => ser(crate::git::git_push(a.path).await),
    git_pull(a: PathArgs) => ser(crate::git::git_pull(a.path).await),
    git_branches(a: PathArgs) => ser(crate::git::git_branches(a.path).await),
    git_checkout(a: GitCheckoutArgs) => ser(crate::git::git_checkout(a.path, a.branch).await),
    git_create_branch(a: GitCreateBranchArgs) =>
        ser(crate::git::git_create_branch(a.path, a.name).await),
    git_init(a: PathArgs) => ser(crate::git::git_init(app.state(), a.path).await),
}

#[test]
fn commit_scope_is_optional_but_not_silently_dropped() {
    let mut args = serde_json::json!({"path": "/repo", "message": "update"});
    assert!(parse_args::<GitCommitArgs>(args.clone())
        .unwrap()
        .expected
        .is_none());
    args["expected"] = serde_json::json!({"files": ["a.txt"], "branch": "topic"});
    let expected = parse_args::<GitCommitArgs>(args.clone())
        .unwrap()
        .expected
        .unwrap();
    assert_eq!(expected.files, ["a.txt"]);
    assert_eq!(expected.branch, "topic");
    args["expected"] = serde_json::json!({"branch": "topic"});
    assert!(parse_args::<GitCommitArgs>(args).is_err());
}
