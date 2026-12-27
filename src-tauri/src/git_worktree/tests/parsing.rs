use super::*;

#[test]
fn pr_input_accepts_numbers_and_urls() {
    assert_eq!(parse_pr_input("1842"), Some(1842));
    assert_eq!(parse_pr_input(" #1842 "), Some(1842));
    assert_eq!(
        parse_pr_input("https://github.com/owner/repo/pull/1842"),
        Some(1842)
    );
    assert_eq!(
        parse_pr_input("https://github.com/owner/repo/pull/1842/files"),
        Some(1842)
    );
    assert_eq!(parse_pr_input("pulls"), None);
    assert_eq!(parse_pr_input("0"), None);
    assert_eq!(parse_pr_input(""), None);
    assert_eq!(
        parse_pr_input("https://github.com/owner/repo/issues/12"),
        None
    );
}

#[test]
fn owner_repo_parses_all_remote_shapes() {
    assert_eq!(
        github_owner_repo("https://github.com/owner/repo.git"),
        Some("owner/repo".to_string())
    );
    assert_eq!(
        github_owner_repo("https://github.com/owner/repo"),
        Some("owner/repo".to_string())
    );
    assert_eq!(
        github_owner_repo("git@github.com:owner/repo.git"),
        Some("owner/repo".to_string())
    );
    assert_eq!(
        github_owner_repo("ssh://git@github.com/owner/repo"),
        Some("owner/repo".to_string())
    );
    assert_eq!(github_owner_repo("https://gitlab.com/owner/repo"), None);
    assert_eq!(github_owner_repo("https://github.com/owner"), None);
}

#[test]
fn porcelain_parses_main_linked_locked_and_detached() {
    let text = "worktree /repo/main\nHEAD aaa111\nbranch refs/heads/main\n\
                \nworktree /repo/wt-1\nHEAD bbb222\nbranch refs/heads/feat\n\
                \nworktree /repo/wt-2\nHEAD ccc333\ndetached\nlocked out on loan\n\
                \nworktree /repo/wt-3\nHEAD ddd444\nbranch refs/heads/b2\nlocked\n\
                \nworktree /repo/wt-4\nHEAD eee555\nbranch refs/heads/gone\nprunable gitdir file points to non-existent location\n";
    let list = parse_worktree_porcelain(text);
    assert_eq!(list.len(), 5);
    assert!(list[0].is_main);
    assert_eq!(list[0].branch.as_deref(), Some("main"));
    assert!(!list[1].is_main);
    assert_eq!(list[1].branch.as_deref(), Some("feat"));
    assert_eq!(list[2].branch, None);
    assert!(list[2].locked);
    assert_eq!(list[2].lock_reason.as_deref(), Some("out on loan"));
    assert!(list[3].locked);
    assert_eq!(list[3].lock_reason, None);
    assert!(!list[3].prunable);
    assert!(list[4].prunable);
    assert!(!list[4].locked);
}
