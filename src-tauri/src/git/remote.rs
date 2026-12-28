use super::open_repo;
use git2::{Repository, StatusOptions};
#[cfg(any(test, target_os = "macos"))]
use std::path::Path;

/// Push/pull run over the network; credential failures should read as
/// actionable guidance, not a libgit2 error dump.
fn map_remote_error(e: git2::Error) -> String {
    let message = e.message().to_string();
    let lower = message.to_lowercase();
    if e.code() == git2::ErrorCode::Auth
        || lower.contains("auth")
        || lower.contains("permission denied")
        || lower.contains("publickey")
        || lower.contains("credentials")
    {
        return format!(
            "git authentication failed: check your credentials / SSH key configuration ({message})"
        );
    }
    message
}
/// Credentials for network remotes, resolved the way the git CLI resolves
/// them: gitconfig credential helpers first (HTTPS: osxkeychain / manager /
/// store…), then ssh-agent. Without this callback libgit2 fails every
/// auth-required remote with "remote authentication required but no callback
/// set".
fn remote_callbacks(config: git2::Config) -> git2::RemoteCallbacks<'static> {
    let mut callbacks = git2::RemoteCallbacks::new();
    callbacks.credentials(move |url, username_from_url, allowed| {
        if allowed.contains(git2::CredentialType::USER_PASS_PLAINTEXT) {
            if let Ok(cred) = git2::Cred::credential_helper(&config, url, username_from_url) {
                return Ok(cred);
            }
        }
        if allowed.contains(git2::CredentialType::SSH_KEY) {
            let username = username_from_url.unwrap_or("git");
            if let Ok(cred) = git2::Cred::ssh_key_from_agent(username) {
                return Ok(cred);
            }
        }
        // Do not fall back to Cred::default(): its DEFAULT credtype never
        // intersects the allowed set, git2-rs maps that to GIT_PASSTHROUGH,
        // and libgit2 then reports the misleading "authentication required
        // but no callback set". Fail with an actionable message instead.
        Err(git2::Error::from_str(&format!(
            "no usable credentials for {url}: configure a git credential helper (HTTPS) or add your key to ssh-agent (SSH)"
        )))
    });
    callbacks
}

/// Config used to resolve remote credentials. libgit2 only reads
/// `/etc/gitconfig` as the system config, but Apple git (Command Line Tools)
/// keeps its system config — including `credential.helper osxkeychain` —
/// under the CLT directory. Append it at system level so credential helper
/// discovery matches the git CLI; without it HTTPS push/pull on a stock
/// macOS machine finds no helper and fails authentication.
fn remote_config(repo: &Repository) -> Result<git2::Config, String> {
    let mut config = repo.config().map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    {
        const APPLE_SYSTEM_CONFIG: &str =
            "/Library/Developer/CommandLineTools/usr/share/git-core/gitconfig";
        let path = Path::new(APPLE_SYSTEM_CONFIG);
        // The System level slot is taken once /etc/gitconfig exists; only
        // fill it from Apple's file when libgit2 found no system config.
        if path.exists() && !Path::new("/etc/gitconfig").exists() {
            config
                .add_file(path, git2::ConfigLevel::System, false)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(config)
}

/// Return the canonical `.git`-suffixed form of an http(s) remote URL.
///
/// GitLab and Gitea serve a `.git`-less `<host>/<owner>/<repo>` http URL with a
/// 301 to the `.git` path. The git CLI follows that transparently, but libgit2
/// (1.9.x) does not: it re-requests the original URL until GIT_HTTP_REPLAY_MAX
/// and then fails with "too many redirects or authentication replays" — before
/// any credential callback runs. Spelled with `.git` there is no redirect and
/// the request authenticates normally. Returns `None` for anything already
/// canonical, non-http(s), or ambiguous (trailing slash, query, fragment).
fn add_dot_git(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    // Only a bare path is safe to rewrite; a query or fragment means this is
    // not a plain repository URL.
    if rest.contains('?') || rest.contains('#') {
        return None;
    }
    // Split the authority from the path at the first '/'. The GitLab/Gitea
    // repository path is `<owner>/<repo>` (nested groups add more segments),
    // so the path must contain a slash; a bare `<host>/<repo>` is ambiguous.
    let (authority, path) = rest.trim_end_matches('/').split_once('/')?;
    if authority.is_empty() || !path.contains('/') || path.ends_with(".git") {
        return None;
    }
    Some(format!("{scheme}://{authority}/{path}.git"))
}

/// Temporarily rewrites the `origin` remote's http(s) URL(s) to their canonical
/// `.git` form for the duration of one network operation, restoring the
/// originals on drop. See [`add_dot_git`] for why. Scoped to a single
/// fetch/push so a pull or push that fails mid-way still leaves the user's
/// config untouched.
struct CanonicalRemoteUrl {
    /// `<repo>/.git/config`, reopened on drop because `git2::Config` is not
    /// `Clone` and the fetch path consumes its own config handle.
    config_path: std::path::PathBuf,
    /// `(key, original value)` pairs to put back verbatim.
    saved: Vec<(String, String)>,
}

impl CanonicalRemoteUrl {
    fn new(repo: &Repository) -> Result<Self, String> {
        let mut config = repo.config().map_err(|e| e.to_string())?;
        let mut saved = Vec::new();
        for key in ["remote.origin.url", "remote.origin.pushurl"] {
            let Ok(original) = config.get_string(key) else {
                continue;
            };
            let Some(fixed) = add_dot_git(&original) else {
                continue;
            };
            if config.set_str(key, &fixed).is_ok() {
                saved.push((key.to_string(), original));
            }
        }
        Ok(Self {
            config_path: repo.path().join("config"),
            saved,
        })
    }
}

impl Drop for CanonicalRemoteUrl {
    fn drop(&mut self) {
        if self.saved.is_empty() {
            return;
        }
        let Ok(mut config) = git2::Config::open(&self.config_path) else {
            return;
        };
        for (key, original) in &self.saved {
            let _ = config.set_str(key, original);
        }
    }
}

fn push_options(config: git2::Config) -> git2::PushOptions<'static> {
    let mut opts = git2::PushOptions::new();
    opts.remote_callbacks(remote_callbacks(config));
    opts
}

fn fetch_options(config: git2::Config) -> git2::FetchOptions<'static> {
    let mut opts = git2::FetchOptions::new();
    opts.remote_callbacks(remote_callbacks(config));
    opts
}

pub(super) fn git_push_blocking(path: &str) -> Result<(), String> {
    let repo = open_repo(path)?;
    let branch = current_branch_name(&repo)?;
    // Rewrite a `.git`-less http remote to its canonical form before the
    // remote handle caches the URL; the guard restores it on drop.
    let _canonical = CanonicalRemoteUrl::new(&repo)?;
    let mut remote = repo
        .find_remote("origin")
        .map_err(|e| format!("no origin remote: {e}"))?;
    let config = remote_config(&repo)?;
    let mut opts = push_options(config);
    remote
        .push(
            &[format!("refs/heads/{branch}:refs/heads/{branch}")],
            Some(&mut opts),
        )
        .map_err(map_remote_error)
}

/// Files the fast-forward would touch that also carry local modifications —
/// the conflict list for a safe (non-force) checkout failure.
fn ff_conflicting_files(repo: &Repository, target: git2::Oid) -> Vec<String> {
    let Ok(head_tree) = repo.head().and_then(|h| h.peel_to_tree()) else {
        return Vec::new();
    };
    let Ok(target_commit) = repo.find_commit(target) else {
        return Vec::new();
    };
    let Ok(target_tree) = target_commit.tree() else {
        return Vec::new();
    };
    let Ok(touched) = repo.diff_tree_to_tree(Some(&head_tree), Some(&target_tree), None) else {
        return Vec::new();
    };
    let mut touched_paths = std::collections::HashSet::new();
    let _ = touched.foreach(
        &mut |delta, _| {
            for p in [delta.old_file().path(), delta.new_file().path()]
                .into_iter()
                .flatten()
            {
                touched_paths.insert(p.to_string_lossy().into_owned());
            }
            true
        },
        None,
        None,
        None,
    );
    let mut opts = StatusOptions::new();
    opts.include_untracked(true).recurse_untracked_dirs(true);
    let Ok(statuses) = repo.statuses(Some(&mut opts)) else {
        return Vec::new();
    };
    statuses
        .iter()
        .filter_map(|s| s.path().map(str::to_string))
        .filter(|p| touched_paths.contains(p))
        .collect()
}

/// Sync body of `git_pull` (network fetch + merge analysis).
pub(super) fn git_pull_blocking(path: &str) -> Result<(), String> {
    let repo = open_repo(path)?;
    let branch = current_branch_name(&repo)?;
    // See git_push: normalize a `.git`-less http remote before find_remote
    // caches the URL; the guard restores the original on drop.
    let _canonical = CanonicalRemoteUrl::new(&repo)?;
    let mut remote = repo
        .find_remote("origin")
        .map_err(|e| format!("no origin remote: {e}"))?;
    let config = remote_config(&repo)?;
    let mut opts = fetch_options(config);
    remote
        .fetch(std::slice::from_ref(&branch), Some(&mut opts), None)
        .map_err(map_remote_error)?;
    let fetch_head = repo
        .find_reference("FETCH_HEAD")
        .map_err(|e| e.to_string())?;
    let fetch_commit = repo
        .reference_to_annotated_commit(&fetch_head)
        .map_err(|e| e.to_string())?;
    let (analysis, _) = repo
        .merge_analysis(&[&fetch_commit])
        .map_err(|e| e.to_string())?;
    if analysis.is_up_to_date() {
        return Ok(());
    }
    if analysis.is_fast_forward() {
        let refname = format!("refs/heads/{branch}");
        let mut reference = repo.find_reference(&refname).map_err(|e| e.to_string())?;
        // Safe checkout (no force): a fast-forward must never clobber
        // uncommitted local edits — report the conflicting files instead.
        // Keep HEAD at the old tree until checkout succeeds, otherwise local
        // edits are compared against the new commit and the index is stranded.
        let target = repo
            .find_commit(fetch_commit.id())
            .map_err(|e| e.to_string())?;
        let mut checkout = git2::build::CheckoutBuilder::new();
        checkout.safe();
        if let Err(e) = repo.checkout_tree(target.as_object(), Some(&mut checkout)) {
            let conflicts = ff_conflicting_files(&repo, fetch_commit.id());
            return Err(if conflicts.is_empty() {
                format!("fast-forward checkout failed: {e}")
            } else {
                format!(
                    "pull would overwrite uncommitted changes in: {}",
                    conflicts.join(", ")
                )
            });
        }
        reference
            .set_target(fetch_commit.id(), "fast-forward")
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    Err("pull requires a merge; not supported in v1".to_string())
}

fn current_branch_name(repo: &Repository) -> Result<String, String> {
    repo.head()
        .ok()
        .filter(|h| h.is_branch())
        .and_then(|h| h.shorthand().map(str::to_string))
        .ok_or_else(|| "detached HEAD".to_string())
}

#[cfg(test)]
mod tests;
