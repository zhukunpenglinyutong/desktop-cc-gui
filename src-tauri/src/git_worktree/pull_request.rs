use super::PrPreview;
use serde::Deserialize;
use std::path::Path;
use tokio::process::Command;

/// Accepts "1842", "#1842", or a GitHub PR URL (any suffix after the number).
pub fn parse_pr_input(input: &str) -> Option<u64> {
    let t = input.trim();
    let bare = t.strip_prefix('#').unwrap_or(t);
    if let Ok(n) = bare.parse::<u64>() {
        return (n > 0).then_some(n);
    }
    let marker = "/pull/";
    let idx = t.find(marker)?;
    let digits: String = t[idx + marker.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u64>().ok().filter(|n| *n > 0)
}

/// Extracts "owner/repo" from a GitHub remote URL (https, ssh://, scp-style).
pub fn github_owner_repo(url: &str) -> Option<String> {
    let path = if let Some(rest) = url.strip_prefix("git@github.com:") {
        rest
    } else {
        url.strip_prefix("https://github.com/")
            .or_else(|| url.strip_prefix("http://github.com/"))
            .or_else(|| url.strip_prefix("ssh://git@github.com/"))?
    };
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    let mut parts = path.split('/');
    let owner = parts.next().filter(|s| !s.is_empty())?;
    let repo = parts.next().filter(|s| !s.is_empty())?;
    if parts.next().is_some() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

#[derive(Debug, Deserialize)]
struct GhPrView {
    title: Option<String>,
    author: Option<GhPrAuthor>,
    additions: Option<i64>,
    deletions: Option<i64>,
    state: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhPrAuthor {
    login: Option<String>,
}

/// `gh pr view` with a hard deadline: the CLI may be absent, logged out, or
/// slow — every failure degrades the preview instead of blocking creation.
async fn gh_pr_view(number: u64, repo_slug: &str) -> Option<GhPrView> {
    let output = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        Command::new("gh")
            .args([
                "pr",
                "view",
                &number.to_string(),
                "--repo",
                repo_slug,
                "--json",
                "title,author,additions,deletions,state",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .await
    })
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

pub(super) async fn resolve_pr(
    repo_path: String,
    input: String,
    suggested_branch: String,
    worktree_path: String,
) -> Result<PrPreview, String> {
    let number = parse_pr_input(&input).ok_or_else(|| "invalid_pr_input".to_string())?;
    let repo = crate::git::open_repo(&repo_path)?;
    let url = repo
        .find_remote("origin")
        .ok()
        .and_then(|r| r.url().map(str::to_string))
        .ok_or_else(|| "no_origin".to_string())?;
    let slug = github_owner_repo(&url).ok_or_else(|| "not_github".to_string())?;
    let branch_conflict = repo
        .find_branch(&suggested_branch, git2::BranchType::Local)
        .is_ok();
    let dir_conflict = Path::new(&worktree_path).exists();

    let gh = gh_pr_view(number, &slug).await;
    Ok(PrPreview {
        number,
        repo: slug,
        degraded: gh.is_none(),
        title: gh.as_ref().and_then(|g| g.title.clone()),
        author: gh.as_ref().and_then(|g| g.author.as_ref()?.login.clone()),
        additions: gh.as_ref().and_then(|g| g.additions),
        deletions: gh.as_ref().and_then(|g| g.deletions),
        state: gh.as_ref().and_then(|g| g.state.clone()),
        branch_conflict,
        dir_conflict,
    })
}
