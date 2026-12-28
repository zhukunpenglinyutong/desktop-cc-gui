use super::super::{grant_root_in, tests::Scratch};
use super::*;

#[test]
fn grant_root_widens_then_revoke_restores_confinement() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    let outside = Scratch::new();
    let file = outside.0.join("routing.json");
    std::fs::write(&file, b"{}").unwrap();
    let file_str = file.to_string_lossy().to_string();

    // Ungranted: the confinement error the frontend pattern-matches on.
    let err = ensure_allowed(&file_str, &db).unwrap_err();
    assert!(err.starts_with("path is outside the registered workspaces"));

    // grant_scope on a file resolves its parent directory.
    let dir = grant_dir_for(&file_str).unwrap();
    let want = strip_verbatim_prefix(std::fs::canonicalize(&outside.0).unwrap());
    assert_eq!(dir, want);

    // Granted: the file is admitted.
    db.add_granted_root(&dir.to_string_lossy()).unwrap();
    assert!(ensure_allowed(&file_str, &db).is_ok());

    // Revoked: rejection returns.
    db.remove_granted_root(&dir.to_string_lossy()).unwrap();
    let err = ensure_allowed(&file_str, &db).unwrap_err();
    assert!(err.starts_with("path is outside the registered workspaces"));
}

#[test]
fn grant_scope_on_directory_grants_itself() {
    let outside = Scratch::new();
    let dir = grant_dir_for(&outside.0.to_string_lossy()).unwrap();
    let want = strip_verbatim_prefix(std::fs::canonicalize(&outside.0).unwrap());
    assert_eq!(dir, want);
}

/// A trailing space is a real part of the filename on Unix; the
/// authorization entry points must resolve it verbatim instead of
/// trimming it into the sibling file without the space.
#[cfg(unix)]
#[test]
fn trailing_space_path_is_authorized_verbatim() {
    let scratch = Scratch::new();
    let plain = scratch.0.join("report");
    let spaced = scratch.0.join("report ");
    std::fs::write(&plain, b"plain").unwrap();
    std::fs::write(&spaced, b"spaced").unwrap();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    db.add_granted_root(&scratch.0.to_string_lossy()).unwrap();

    let resolved = ensure_allowed(&spaced.to_string_lossy(), &db).unwrap();
    assert_eq!(resolved, std::fs::canonicalize(&spaced).unwrap());

    let grant = grant_dir_for(&spaced.to_string_lossy()).unwrap();
    let want = strip_verbatim_prefix(std::fs::canonicalize(&scratch.0).unwrap());
    assert_eq!(grant, want);
}

#[test]
fn grant_for_file_under_uncreated_dirs_creates_and_admits_them() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    let outside = Scratch::new();
    let file = outside
        .0
        .join("investigate")
        .join("deeper")
        .join("dump.sql");
    let file_str = file.to_string_lossy().to_string();

    // Two levels are missing: the scope is still the file's directory.
    let dir = grant_dir_for(&file_str).unwrap();
    let base = strip_verbatim_prefix(std::fs::canonicalize(&outside.0).unwrap());
    assert_eq!(dir, base.join("investigate").join("deeper"));

    // Granting creates it, so the engine sees a real root on next launch.
    grant_root_in(&db, &file_str).unwrap();
    assert!(dir.is_dir());
    assert!(ensure_allowed(&file_str, &db).is_ok());
}

#[test]
fn lenient_canonicalize_rejects_parent_hop_past_missing_dir() {
    let outside = Scratch::new();
    let hop = outside.0.join("missing").join("..").join("x.txt");
    assert!(canonicalize_lenient(&hop).is_err());
    // Same rule when the hop pops a directory that does exist: only the
    // platform's path parser decides what `..` leaves behind, so the
    // tail after it may name a directory nobody created.
    std::fs::create_dir(outside.0.join("sub")).unwrap();
    let hop = outside
        .0
        .join("sub")
        .join("..")
        .join("missing")
        .join("x.txt");
    assert!(canonicalize_lenient(&hop).is_err());
}

#[cfg(unix)]
#[test]
fn lenient_canonicalize_refuses_dangling_symlink() {
    let workspace = Scratch::new();
    let elsewhere = Scratch::new();
    let link = workspace.0.join("link");
    std::os::unix::fs::symlink(elsewhere.0.join("not-yet"), &link).unwrap();
    // Lexically inside the workspace, but writes would follow the link out.
    assert!(canonicalize_lenient(&link.join("f.txt")).is_err());
    assert!(canonicalize_lenient(&link).is_err());
}

/// A workspace row registered from another host (`meta.wsl`, written only
/// by the plugin path for distro paths that do not exist here) is a path on
/// *that* host: the same spelling on this machine is a different directory,
/// so it must not widen the local read scope. Local worktrees carry
/// `meta.worktree` and stay authorized.
#[test]
fn content_roots_skip_remote_workspaces_but_keep_local_worktrees() {
    let scratch = Scratch::new();
    let worktree = Scratch::new();
    let remote_path = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    let insert = |id: &str, dir: &Path, meta: Option<&str>| {
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id, path, name, meta) VALUES(?1, ?2, 'ws', ?3)",
                rusqlite::params![id, dir.to_string_lossy().to_string(), meta],
            )
            .unwrap();
    };
    insert(
        "w-worktree",
        &worktree.0,
        Some(r#"{"worktree":{"branch":"feature"}}"#),
    );
    insert(
        "w-remote",
        &remote_path.0,
        Some(r#"{"wsl":{"hostId":"h1","distro":"Ubuntu"}}"#),
    );

    let roots: Vec<PathBuf> = content_roots(&db)
        .into_iter()
        .map(strip_verbatim_prefix)
        .collect();
    let canonical = |dir: &Path| strip_verbatim_prefix(std::fs::canonicalize(dir).unwrap());
    assert!(
        roots.contains(&canonical(&worktree.0)),
        "a local worktree stays authorized: {roots:?}"
    );
    assert!(
        !roots.contains(&canonical(&remote_path.0)),
        "a remote record must not authorize the local path of the same name: {roots:?}"
    );
}

/// Extension table for the preview surface: the image types a Markdown
/// document can reference, and nothing else. `/file` used to answer with
/// `text/html` for a page sitting in an authorized tree.
#[test]
fn image_content_types_cover_the_preview_and_nothing_else() {
    for (name, mime) in [
        ("a.png", "image/png"),
        ("a.PNG", "image/png"),
        ("a.jpg", "image/jpeg"),
        ("a.jpeg", "image/jpeg"),
        ("a.apng", "image/apng"),
        ("a.avif", "image/avif"),
        ("a.bmp", "image/bmp"),
        ("a.gif", "image/gif"),
        ("a.ico", "image/x-icon"),
        ("a.svg", "image/svg+xml"),
        ("a.webp", "image/webp"),
    ] {
        assert_eq!(image_content_type(Path::new(name)), Some(mime), "{name}");
    }
    for name in [
        "sample.html",
        "notes.txt",
        "README.md",
        "plugin.json",
        "no-extension",
        "x.png.html",
        "bundle.zip",
    ] {
        assert_eq!(image_content_type(Path::new(name)), None, "{name}");
    }
}

/// An SVG is a document when its URL is opened directly, and XML can carry
/// script; `<img>` use ignores response CSP, so the preview is unaffected.
#[test]
fn svg_responses_forbid_script_when_opened_directly() {
    let png = image_response_headers("image/png");
    assert!(png.contains(&("x-content-type-options", "nosniff")));
    assert!(
        !png.iter()
            .any(|(name, _)| *name == "content-security-policy"),
        "a PNG rendered through <img> needs no CSP"
    );

    let svg = image_response_headers("image/svg+xml");
    let csp = svg
        .iter()
        .find(|(name, _)| *name == "content-security-policy")
        .map(|(_, value)| *value)
        .expect("a directly opened SVG needs a CSP");
    assert!(csp.contains("default-src 'none'"), "{csp}");
    assert!(
        csp.contains("sandbox"),
        "a directly opened SVG must not run script: {csp}"
    );
}

/// `\\?\UNC\server\share` is the verbatim spelling of `\\server\share`.
/// Dropping only `\\?\` leaves `UNC\server\share`, which no request path
/// and no root ever starts with, so a workspace on a network share stopped
/// matching in the web route (it compared the request against that form).
#[test]
fn strips_the_verbatim_prefix_from_drive_and_unc_paths() {
    assert_eq!(
        strip_verbatim_prefix(PathBuf::from(r"\\?\D:\proj\pic.png")),
        PathBuf::from(r"D:\proj\pic.png")
    );
    assert_eq!(
        strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\srv\share\pic.png")),
        PathBuf::from(r"\\srv\share\pic.png")
    );
    // Already-normal spellings are untouched.
    assert_eq!(
        strip_verbatim_prefix(PathBuf::from(r"D:\proj\pic.png")),
        PathBuf::from(r"D:\proj\pic.png")
    );
    assert_eq!(
        strip_verbatim_prefix(PathBuf::from(r"\\srv\share\pic.png")),
        PathBuf::from(r"\\srv\share\pic.png")
    );
}

/// Every spelling Windows accepts for `\\server\share` has to reach the same
/// lexical gate. `//server/share/pic.png` is what a URL-shaped path looks
/// like when it is *not* a web address, and `\\server/share\pic.png` is
/// what a mixed-spelling path looks like: both used to parse as `None` and
/// went on to `canonicalize` — an SMB round trip for a share nobody granted.
#[test]
fn unc_share_root_accepts_every_windows_separator_spelling() {
    let share = Some(PathBuf::from(r"\\srv\share"));
    for spelling in [
        r"\\srv\share\pic.png",
        "//srv/share/pic.png",
        r"\\srv/share\pic.png",
        "//srv/share\\pic.png",
        r"\\srv\share",
        r"\\?\UNC\srv\share\pic.png",
    ] {
        assert_eq!(unc_share_root(Path::new(spelling)), share, "{spelling}");
    }
    // A local path is never a share, whichever separator it uses.
    for spelling in [
        r"C:\proj\pic.png",
        "C:/proj/pic.png",
        "/tmp/pic.png",
        r"\\srv",
        "//srv",
        // `//cdn.example.invalid/a.png` is *share-shaped* lexically; the
        // frontend turns a scheme-relative web address into `https:` before
        // it can ever become a path (markdown-image-src.ts), so no request
        // reaches here in that shape.
    ] {
        assert_eq!(unc_share_root(Path::new(spelling)), None, "{spelling}");
    }
}
