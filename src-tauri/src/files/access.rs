use std::path::{Component, Path, PathBuf};

/// Canonicalize a path that may not exist yet: resolve its nearest existing
/// ancestor and re-append the missing names (an agent's write target, and so
/// its grant request, can sit under directories nobody has created yet).
/// Only truly absent components are re-appended: a dangling symlink resolves
/// nowhere, and its lexical tail would escape the root being checked.
pub(crate) fn canonicalize_lenient(path: &Path) -> Result<PathBuf, String> {
    match std::fs::canonicalize(path) {
        Ok(resolved) => return Ok(resolved),
        Err(e)
            if e.kind() != std::io::ErrorKind::NotFound
                || std::fs::symlink_metadata(path).is_ok() =>
        {
            return Err(format!("cannot resolve {}: {e}", path.display()));
        }
        Err(_) => {}
    }
    let unresolved = || format!("cannot resolve {}", path.display());
    // `..` outside the verified prefix is not something we may reproduce
    // lexically: whether a hop over a missing directory still resolves
    // depends on the platform's path parser (Unix fails component-wise,
    // Windows' Win32 layer collapses `..` before touching the filesystem),
    // so the result would diverge per OS. Refuse instead of guessing.
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(unresolved());
    }
    // `file_name` is None for a trailing `..`, which cannot be resolved
    // lexically once the directory before it is missing.
    let name = path.file_name().ok_or_else(unresolved)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(unresolved)?;
    Ok(canonicalize_lenient(parent)?.join(name))
}

/// Locally registered workspaces plus user-granted directories: the trees the
/// user has authorized *on this machine* (a workspace registered from another
/// host is a label, not an authorization — see `db::local_workspace_paths`).
/// This is the one scope definition every consumer reuses —
/// the IPC file commands (`ensure_allowed`) and the preview image reads
/// (`read_scoped_image`, therefore the desktop protocol and the web bridge's
/// `/file` route) — so none of them can drift into its own allow-list. The
/// pasted-image sandbox is deliberately not here: it lives under the
/// never-served app home.
pub(crate) fn content_roots(db: &crate::db::Db) -> Vec<PathBuf> {
    // `local_workspace_paths`, not `workspace_paths`: a record registered from
    // another host (`meta.wsl`) names a path on *that* host, and the same
    // spelling here is a different directory the user never authorized.
    db.local_workspace_paths()
        .unwrap_or_default()
        .iter()
        .chain(db.granted_roots().unwrap_or_default().iter())
        .filter_map(|w| canonicalize_lenient(Path::new(w)).ok())
        .collect()
}

/// Workspace roots, user-granted directories and the pasted-images sandbox
/// are the only trees the file commands may touch: `path` comes over IPC and
/// would otherwise be an arbitrary-filesystem primitive.
fn allowed_roots(db: &crate::db::Db) -> Vec<PathBuf> {
    let mut roots = content_roots(db);
    let pasted = crate::engine::images::pasted_images_dir();
    if let Ok(resolved) = canonicalize_lenient(&pasted) {
        roots.push(resolved);
    }
    roots
}

/// One canonical spelling for a request path and for every boundary root:
/// symlinks and junctions resolved, Windows' verbatim prefix (`\\?\`) dropped.
/// Two things went wrong when the sides were spelled differently: an app-data
/// dir linked into a granted tree slipped past the deny list (the configured
/// spelling never matched the real directory), and a `$HOME` handed out as
/// `/var/...` while the request canonicalized to `/private/var/...` (macOS)
/// refused an ordinary home image.
pub(crate) fn boundary_path(path: &Path) -> Option<PathBuf> {
    // `canonicalize_lenient` also covers a root that was never created (a
    // fresh `~/.ssh`): it resolves the deepest existing ancestor and
    // re-appends the missing names, so the comparison stays meaningful.
    canonicalize_lenient(path).ok().map(strip_verbatim_prefix)
}

/// Extension → MIME for the images a preview may reference. Everything else is
/// refused: `/file` used to hand out any file inside an authorized tree, so a
/// script-free `sample.html` came back as `text/html` on the web app's own
/// origin, where no script is needed to be same-origin with CC GUI.
pub(crate) fn image_content_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "apng" => "image/apng",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "jpe" | "jpeg" | "jpg" => "image/jpeg",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// Headers every preview-image response carries, for both read surfaces
/// (desktop `ccgui-asset`, web `/file`).
///
/// `nosniff` keeps a text file named `x.png` from being sniffed into a
/// document. An SVG is a *document* when its URL is opened directly and XML can
/// carry script, so it also gets a CSP that forbids everything and sandboxes
/// it (`<img>` use ignores response CSP, so previews are unaffected).
/// `no-store` is what makes a revoked grant stop mattering immediately instead
/// of after a cache eviction.
pub(crate) fn image_response_headers(mime: &'static str) -> Vec<(&'static str, &'static str)> {
    let mut headers = vec![
        ("x-content-type-options", "nosniff"),
        ("cache-control", "no-store"),
    ];
    if mime == "image/svg+xml" {
        headers.push((
            "content-security-policy",
            "default-src 'none'; style-src 'unsafe-inline'; sandbox",
        ));
    }
    headers
}

/// Share root of a Windows network path (`\\server\share`), parsed lexically.
///
/// `None` for a local path. This deliberately never touches the filesystem: an
/// unauthorized share has to be refused *before* anything canonicalizes it, or a
/// preview request turns into an SMB lookup — a network round trip for a path
/// nobody granted, and on some hosts a credential prompt attached to it.
///
/// Windows accepts `/` wherever it accepts `\`, so `//server/share/a.png` and
/// `\\server/share\a.png` name the same share as the canonical spelling. One
/// form is produced first: a request that spells the share the other way must
/// not skip the gate and land in `canonicalize` — the network round trip this
/// function exists to prevent.
fn unc_share_root(path: &Path) -> Option<PathBuf> {
    let text = path.to_string_lossy().replace('/', "\\");
    // `\\?\UNC\server\share` is the verbatim spelling of `\\server\share`.
    let rest = match text.strip_prefix(r"\\?\") {
        Some(verbatim) => verbatim.strip_prefix("UNC\\")?,
        None => text.strip_prefix(r"\\")?,
    };
    let mut parts = rest.splitn(3, '\\');
    let server = parts.next().filter(|part| !part.is_empty())?;
    let share = parts.next().filter(|part| !part.is_empty())?;
    Some(PathBuf::from(format!(r"\\{server}\{share}")))
}

/// The preview surface's read boundary, resolved for the request in hand:
/// `$HOME` plus the workspaces and granted directories registered *right now*,
/// minus the app home and the credential dirs. Deny beats allow.
pub(crate) struct ImageBoundary {
    allow: Vec<PathBuf>,
    deny: Vec<PathBuf>,
}

impl ImageBoundary {
    fn current(db: &crate::db::Db) -> Self {
        let home = boundary_path(&crate::paths::home_dir());
        let mut allow: Vec<PathBuf> = home.iter().cloned().collect();
        // `content_roots` already resolved symlinks; only the Windows verbatim
        // prefix has to be dropped to spell them like a request path.
        allow.extend(content_roots(db).into_iter().map(strip_verbatim_prefix));

        let mut deny: Vec<PathBuf> = Vec::new();
        // Portable mode can move the app home outside `$HOME`, where the static
        // deny list cannot reach it.
        deny.extend(boundary_path(&crate::paths::app_home()));
        if let Some(home) = &home {
            for name in [".ssh", ".aws", ".gnupg", ".ccgui-next"] {
                deny.extend(boundary_path(&home.join(name)));
            }
        }
        Self { allow, deny }
    }

    /// `canonical` comes from [`boundary_path`]. Deny roots are tested first: a
    /// grant that happens to contain the app home (or a link pointing into it)
    /// must not re-open it.
    fn allows(&self, canonical: &Path) -> bool {
        !self.deny.iter().any(|root| canonical.starts_with(root))
            && self.allow.iter().any(|root| canonical.starts_with(root))
    }

    /// Prefix-only coverage for a path that must not be touched yet (a network
    /// share root). Deny first, as everywhere; on the allow side a root may sit
    /// inside the share (`\\nas\projects\app`) — the real-path check after
    /// canonicalization narrows it down.
    fn covers_lexically(&self, path: &Path) -> bool {
        !self.deny.iter().any(|root| path.starts_with(root))
            && self
                .allow
                .iter()
                .any(|root| path.starts_with(root) || root.starts_with(path))
    }
}

/// Canonical spelling of the *requested* path. Kept apart from
/// [`boundary_path`] (which also resolves the boundary's own roots) so tests can
/// count how often untrusted input reaches the filesystem: a network share must
/// be authorized before the first such probe.
fn request_path(path: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    REQUEST_PATH_PROBES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    boundary_path(path)
}

/// How many times a requested path has been canonicalized (tests only).
#[cfg(test)]
static REQUEST_PATH_PROBES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn request_path_probes() -> usize {
    REQUEST_PATH_PROBES.load(std::sync::atomic::Ordering::Relaxed)
}

/// The one authorization step behind every preview image read. Both read
/// surfaces call it, and it re-reads the database on every call, so revoking a
/// grant, removing a workspace or granting again takes effect on the next
/// request instead of the next launch — which is what the settings page
/// promises and what a session-long asset scope could not do.
pub(crate) fn read_scoped_image(
    path: &Path,
    db: &crate::db::Db,
) -> Option<(Vec<u8>, &'static str)> {
    const MAX_BYTES: u64 = 64 * 1024 * 1024;
    // The extension decides first: it is pure, so a non-image never costs a
    // filesystem probe (and an unmapped extension is never served, whatever the
    // file contains). The type that gets served is re-derived from the resolved
    // target below.
    image_content_type(path)?;
    // Only the preview knows the document directory. Resolving a relative
    // path here would silently look in the app's working directory instead.
    if !path.is_absolute() {
        return None;
    }
    let boundary = ImageBoundary::current(db);
    // A Windows share is decided lexically *before* the first probe: an
    // unauthorized share must not be looked at, and an authorized one is
    // re-checked against its canonical path below.
    if let Some(share) = unc_share_root(path) {
        if !boundary.covers_lexically(&share) {
            return None;
        }
    }
    let canonical = request_path(path)?;
    // Boundary before existence: nothing outside it may learn whether a file
    // is there. `canonical` is the *real* target, so a link pointing into a
    // denied tree is refused here rather than by its own name.
    if !boundary.allows(&canonical) || !canonical.is_file() {
        return None;
    }
    // The requested name is only a hint: `pic.png` may be a symlink to
    // `note.txt`, which the early filter above would happily have typed as an
    // image. The realized target decides the type, and a target that is not an
    // image is refused — a text file must never leave here labelled `image/png`.
    let mime = image_content_type(&canonical)?;
    if std::fs::metadata(&canonical).ok()?.len() > MAX_BYTES {
        return None;
    }
    Some((std::fs::read(&canonical).ok()?, mime))
}

pub(crate) fn ensure_allowed(path: &str, db: &crate::db::Db) -> Result<PathBuf, String> {
    // No trim: a trailing-space filename is a real, distinct path. Only a
    // whitespace-only input is rejected as empty.
    if path.trim().is_empty() {
        return Err("empty path".to_string());
    }
    let resolved = canonicalize_lenient(Path::new(path))?;
    let roots = allowed_roots(db);
    if roots.iter().any(|root| resolved.starts_with(root)) {
        Ok(resolved)
    } else {
        Err(format!("path is outside the registered workspaces: {path}"))
    }
}

/// Windows `canonicalize` returns verbatim paths (`\\?\C:\...`); strip the
/// prefix so granted roots are stored and displayed in normal form.
/// Comparisons re-canonicalize both sides, so stripping is lossless here.
///
/// `\\?\UNC\server\share` is the verbatim spelling of `\\server\share`: dropping
/// only `\\?\` would leave a literal `UNC\server\share` that no request path
/// ever starts with, so a workspace on a network share stopped matching.
pub(crate) fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

/// The directory a grant for `path` would cover: the path itself when it is
/// a directory, otherwise its parent (granting a single file would not cover
/// its siblings, which is never what the file-tree user wants).
pub(super) fn grant_dir_for(path: &str) -> Result<PathBuf, String> {
    let resolved = canonicalize_lenient(Path::new(path))?;
    let dir = if resolved.is_dir() {
        resolved
    } else {
        resolved
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| format!("cannot resolve {path}"))?
            .to_path_buf()
    };
    Ok(strip_verbatim_prefix(dir))
}

#[cfg(test)]
mod tests;
