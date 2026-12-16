//! `ccgui-asset://` — the local images a Markdown preview references.
//!
//! Tauri's asset protocol answers from a glob scope fixed when the app starts,
//! and that scope cannot shrink: `allow_directory` only ever adds. The settings
//! page promises the opposite ("撤销后立即不可访问"), and a workspace added
//! mid-session had to be allowed by widening the same session-long scope, so a
//! revoked directory kept serving its images until the next launch. This
//! protocol asks the database on *every* request instead
//! (`files::read_scoped_image`): the boundary is canonicalized, the app home and
//! the credential dirs are denied first, and the current workspaces / granted
//! roots decide per call — so revoking, removing a workspace or granting again
//! all take effect on the next fetch.
//!
//! Only validated images are served, and only as an image: this is not a file
//! reader. Responses also carry `no-store` (a cached image would outlive the
//! grant that allowed it) and, for SVG, a CSP that blocks script when the URL is
//! opened directly.
//!
//! The frontend builds these URLs in `src/lib/platform.ts` (`fileUrl`); the app
//! CSP needs `img-src ccgui-asset: http://ccgui-asset.localhost`.

use std::path::Path;
use std::sync::Arc;

use tauri::http::{header, HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use tauri::{Manager, Runtime};

use crate::files;

/// Scheme name; Windows maps custom protocols to `http://<name>.localhost`.
pub const PROTOCOL: &str = "ccgui-asset";

/// `%XX` → byte. A malformed escape is rejected rather than passed through:
/// these URLs are only ever produced by the frontend's `encodeURIComponent`.
fn percent_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    let mut bytes = input.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        let high = (bytes.next()? as char).to_digit(16)?;
        let low = (bytes.next()? as char).to_digit(16)?;
        out.push((high * 16 + low) as u8);
    }
    Some(out)
}

fn text_response(status: StatusCode, message: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(message.as_bytes().to_vec())
        .expect("static asset response")
}

fn handle(request: &Request<Vec<u8>>, db: &crate::db::Db) -> Response<Vec<u8>> {
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return text_response(StatusCode::METHOD_NOT_ALLOWED, "only GET and HEAD");
    }
    // The whole absolute path travels in one percent-encoded segment (same
    // shape as `convertFileSrc`), so a colon or backslash never splits it.
    let encoded = request.uri().path().trim_start_matches('/');
    let Some(decoded) = percent_decode(encoded) else {
        return text_response(StatusCode::BAD_REQUEST, "invalid path");
    };
    let Ok(path) = String::from_utf8(decoded) else {
        return text_response(StatusCode::BAD_REQUEST, "path is not utf-8");
    };
    let Some((bytes, mime)) = files::read_scoped_image(Path::new(&path), db) else {
        // Same answer for "no such file" and "not authorized": a path outside
        // the boundary must not learn whether anything is there.
        return text_response(StatusCode::NOT_FOUND, "not found");
    };

    let body = if request.method() == Method::HEAD { Vec::new() } else { bytes };
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .body(body)
        .expect("static asset response");
    for (name, value) in files::image_response_headers(mime) {
        response
            .headers_mut()
            .insert(HeaderName::from_static(name), HeaderValue::from_static(value));
    }
    response
}

pub(crate) fn register<R: Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder.register_asynchronous_uri_scheme_protocol(PROTOCOL, |context, request, responder| {
        let db = context
            .app_handle()
            .try_state::<Arc<crate::db::Db>>()
            .map(|state| Arc::clone(&state));
        // Off the webview thread *and* off the async workers: every request
        // reads the database and the file, and a preview can pull a handful of
        // images at once.
        tauri::async_runtime::spawn_blocking(move || {
            let response = match db {
                Some(db) => handle(&request, &db),
                None => text_response(StatusCode::NOT_FOUND, "asset scope unavailable"),
            };
            responder.respond(response);
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn png() -> [u8; 8] {
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
    }

    struct Scratch(PathBuf);
    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{tag}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `$HOME` steered away from the scratch trees, under the crate-wide lock so
    /// it cannot race the other HOME-mutating tests. Without this the files
    /// below sit inside the real profile, where the home root allows them: every
    /// revocation assertion would then pass (or fail) for the wrong reason.
    struct TestHome {
        dir: PathBuf,
        previous: Option<std::ffi::OsString>,
        _guard: parking_lot::MutexGuard<'static, ()>,
    }

    impl TestHome {
        fn new() -> Self {
            let guard = crate::paths::HOME_ENV_LOCK.lock();
            let dir = std::env::temp_dir().join(format!("ccgui-asset-home-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let previous = std::env::var_os("HOME");
            std::env::set_var("HOME", &dir);
            Self { dir, previous, _guard: guard }
        }
    }

    impl Drop for TestHome {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The URL the frontend's `fileUrl` builds: the absolute path, percent
    /// encoded, as one segment.
    fn get(path: &Path) -> Request<Vec<u8>> {
        let encoded: String = path
            .to_string_lossy()
            .bytes()
            .map(|byte| {
                let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
                if safe {
                    (byte as char).to_string()
                } else {
                    format!("%{byte:02X}")
                }
            })
            .collect();
        Request::builder()
            .method(Method::GET)
            .uri(format!("/{encoded}"))
            .body(Vec::new())
            .unwrap()
    }

    /// Register a workspace the way `add_workspace` does: the row every
    /// boundary reader (`files::content_roots`) reads.
    fn add_workspace(db: &crate::db::Db, path: &Path) {
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id, path, name) VALUES(?1, ?2, 'proj')",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    path.to_string_lossy().to_string()
                ],
            )
            .unwrap();
    }

    fn header_of<'a>(response: &'a Response<Vec<u8>>, name: &str) -> Option<&'a str> {
        response.headers().get(name).and_then(|value| value.to_str().ok())
    }

    /// The maintainer's desktop repro: `D:\proj` added as a workspace outside
    /// `$HOME`, its `README.md` references `./pic.png`. The protocol is the
    /// real reader, so this asserts the bytes it hands the webview.
    #[test]
    fn serves_authorized_workspace_images_outside_home() {
        let _home = TestHome::new();
        let scratch = Scratch::new("ccgui-asset-db");
        let workspace = Scratch::new("ccgui-asset-ws");
        let pic = workspace.0.join("pic.png");
        std::fs::write(&pic, png()).unwrap();

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        add_workspace(&db, &workspace.0);

        let response = handle(&get(&pic), &db);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.body(), &png().to_vec());
        assert_eq!(header_of(&response, "content-type"), Some("image/png"));
        assert_eq!(header_of(&response, "x-content-type-options"), Some("nosniff"));
        assert_eq!(
            header_of(&response, "cache-control"),
            Some("no-store"),
            "a cached image would outlive the grant that allowed it"
        );
    }

    /// All three settings-page promises, on the desktop surface: revoking a
    /// directory, removing a workspace, and granting (or re-adding) again. The
    /// old fix widened a session-long asset scope, so only the first request
    /// after a restart changed its answer.
    #[test]
    fn revoke_remove_and_regrant_take_effect_on_the_next_request() {
        let _home = TestHome::new();
        let scratch = Scratch::new("ccgui-asset-db2");
        let granted = Scratch::new("ccgui-asset-granted");
        let workspace = Scratch::new("ccgui-asset-ws2");
        std::fs::write(granted.0.join("pic.png"), png()).unwrap();
        std::fs::write(workspace.0.join("pic.png"), png()).unwrap();
        let granted_pic = granted.0.join("pic.png");
        let workspace_pic = workspace.0.join("pic.png");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        db.add_granted_root(&granted.0.to_string_lossy()).unwrap();

        assert_eq!(handle(&get(&granted_pic), &db).status(), StatusCode::OK);
        db.remove_granted_root(&granted.0.to_string_lossy()).unwrap();
        assert_eq!(
            handle(&get(&granted_pic), &db).status(),
            StatusCode::NOT_FOUND,
            "撤销目录授权后，下一次取图必须被拒"
        );

        db.add_granted_root(&granted.0.to_string_lossy()).unwrap();
        assert_eq!(
            handle(&get(&granted_pic), &db).status(),
            StatusCode::OK,
            "重新授权后立即可读"
        );

        add_workspace(&db, &workspace.0);
        assert_eq!(handle(&get(&workspace_pic), &db).status(), StatusCode::OK);
        db.0.lock().execute("DELETE FROM workspaces", []).unwrap();
        assert_eq!(
            handle(&get(&workspace_pic), &db).status(),
            StatusCode::NOT_FOUND,
            "移除工作区后，下一次取图必须被拒"
        );
    }

    /// A workspace row registered from another host (`meta.wsl`) names a path
    /// on *that* host; the same spelling here is a different directory. It used
    /// to authorize the local one, so the desktop preview could read images from
    /// a plain local folder that was never granted.
    #[test]
    fn remote_workspace_record_does_not_authorize_the_local_path() {
        let _home = TestHome::new();
        let scratch = Scratch::new("ccgui-asset-remote");
        let local = Scratch::new("ccgui-asset-remote-local");
        std::fs::write(local.0.join("pic.png"), png()).unwrap();
        let pic = local.0.join("pic.png");

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id, path, name, meta) VALUES('w1', ?1, 'proj', ?2)",
                rusqlite::params![
                    local.0.to_string_lossy().to_string(),
                    r#"{"wsl":{"hostId":"h1","distro":"Ubuntu"}}"#
                ],
            )
            .unwrap();

        assert_eq!(
            handle(&get(&pic), &db).status(),
            StatusCode::NOT_FOUND,
            "远程工作区记录不能授权本机同名目录"
        );
        db.add_granted_root(&local.0.to_string_lossy()).unwrap();
        assert_eq!(
            handle(&get(&pic), &db).status(),
            StatusCode::OK,
            "另行授予本地目录权限后应可读"
        );
        db.remove_granted_root(&local.0.to_string_lossy()).unwrap();
        assert_eq!(
            handle(&get(&pic), &db).status(),
            StatusCode::NOT_FOUND,
            "撤销本地权限后应再次拒绝"
        );
    }

    #[test]
    fn relative_image_requests_never_probe_the_process_working_directory() {
        let _home = TestHome::new();
        let scratch = Scratch::new("ccgui-asset-relative");
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        let before = files::request_path_probes();
        for path in ["skills/demo/pic.png", "./pic.png", "../pic.png"] {
            assert_eq!(handle(&get(Path::new(path)), &db).status(), StatusCode::NOT_FOUND);
        }
        assert_eq!(files::request_path_probes(), before);
    }

    /// A Windows share path is untrusted input: `\\srv\share\pic.png` in a
    /// preview used to reach `canonicalize` — a network round trip, possibly a
    /// credential prompt — before any authorization check. A share nothing
    /// covers must not be looked at, not even once, whichever separator the
    /// request spells it with.
    #[test]
    fn unauthorized_share_is_refused_before_any_filesystem_access() {
        let _home = TestHome::new();
        let scratch = Scratch::new("ccgui-asset-share");
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();

        for spelling in [
            r"\\ccgui-test.invalid\share\pic.png",
            "//ccgui-test.invalid/share/pic.png",
            r"\\ccgui-test.invalid/share\pic.png",
            "//ccgui-test.invalid/share\\pic.png",
        ] {
            let before = files::request_path_probes();
            let response = handle(&get(Path::new(spelling)), &db);
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{spelling}");
            assert_eq!(
                files::request_path_probes(),
                before,
                "{spelling}: an unauthorized share must not be touched, not even once"
            );
        }
    }

    /// File link for the "the name is only a hint" cases. Windows needs
    /// Developer Mode or the symlink privilege; a host that refuses is reported
    /// instead of leaving a case that silently proves nothing.
    fn file_link(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target, link).is_ok()
        }
    }

    /// `pic.png` in a granted tree used to be typed by its *name* alone, so a
    /// symlink to a text file left this surface as 200 `image/png` with the
    /// text bytes in the body. The resolved target decides the type now: an
    /// image link is served with the target's own MIME, anything else is
    /// refused, and a link into a denied tree is refused by the boundary —
    /// which sees the real path, not the link name.
    #[test]
    fn a_link_named_like_an_image_is_judged_by_its_target() {
        let _home = TestHome::new();
        let scratch = Scratch::new("ccgui-asset-link");
        let workspace = Scratch::new("ccgui-asset-link-ws");
        let outside = Scratch::new("ccgui-asset-link-out");
        std::fs::write(workspace.0.join("real.png"), png()).unwrap();
        std::fs::write(workspace.0.join("shot.jpg"), png()).unwrap();
        std::fs::write(workspace.0.join("note.txt"), b"plain text, not an image").unwrap();
        std::fs::write(outside.0.join("secret.png"), png()).unwrap();
        if !file_link(&workspace.0.join("real.png"), &workspace.0.join("alias.png"))
            || !file_link(&workspace.0.join("note.txt"), &workspace.0.join("text.png"))
            || !file_link(&outside.0.join("secret.png"), &workspace.0.join("away.png"))
        {
            eprintln!("skipped: this host does not allow file symlinks");
            return;
        }

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        add_workspace(&db, &workspace.0);

        // A link to a real image still works, and reports the target's type.
        let alias = handle(&get(&workspace.0.join("alias.png")), &db);
        assert_eq!(alias.status(), StatusCode::OK);
        assert_eq!(header_of(&alias, "content-type"), Some("image/png"));
        assert_eq!(alias.body().as_slice(), png().as_slice());
        if file_link(&workspace.0.join("shot.jpg"), &workspace.0.join("photo.png")) {
            let photo = handle(&get(&workspace.0.join("photo.png")), &db);
            assert_eq!(photo.status(), StatusCode::OK);
            assert_eq!(
                header_of(&photo, "content-type"),
                Some("image/jpeg"),
                "the served type follows the target, not the link name"
            );
        }

        // A link to text is not an image, whatever it is called.
        let text = handle(&get(&workspace.0.join("text.png")), &db);
        assert_eq!(text.status(), StatusCode::NOT_FOUND);

        // A link pointing out of the boundary stays out of it.
        assert_eq!(
            handle(&get(&workspace.0.join("away.png")), &db).status(),
            StatusCode::NOT_FOUND
        );
    }

    /// An authorized share passes the lexical gate and only then gets the
    /// real-path re-check — that is what makes a workspace living on a share
    /// readable while keeping the gate in front of the network.
    ///
    /// `\\localhost\C$` is the one share a Windows test host reliably has; on a
    /// host without it (or on macOS/Linux, where this is not a share at all) the
    /// case is reported as skipped instead of silently passing.
    #[test]
    fn authorized_share_is_read_after_the_lexical_gate() {
        let _home = TestHome::new();
        let scratch = Scratch::new("ccgui-asset-share2");
        let share = Path::new(r"\\localhost\C$");
        let image = share.join(r"Windows\Web\Wallpaper\Windows\img0.jpg");
        if !image.is_file() {
            eprintln!(r"skipped: no reachable \localhost\C$ share on this host");
            return;
        }

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        db.add_granted_root(&share.to_string_lossy()).unwrap();

        let before = files::request_path_probes();
        let response = handle(&get(&image), &db);
        assert_eq!(
            files::request_path_probes(),
            before + 1,
            "an authorized share must reach the real-path check"
        );
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(header_of(&response, "content-type"), Some("image/jpeg"));
        assert!(!response.body().is_empty());
    }

    /// A page, a file outside the boundary and a non-image in an authorized
    /// tree all get the same answer — and a directory named `x.png` is not a
    /// file to serve either.
    #[test]
    fn refuses_pages_and_unauthorized_neighbours() {
        let _home = TestHome::new();
        let scratch = Scratch::new("ccgui-asset-db3");
        let workspace = Scratch::new("ccgui-asset-ws3");
        let outsider = Scratch::new("ccgui-asset-out");
        std::fs::write(workspace.0.join("sample.html"), "<h1>no script</h1>").unwrap();
        std::fs::write(workspace.0.join("pic.png"), png()).unwrap();
        std::fs::write(outsider.0.join("pic.png"), png()).unwrap();
        std::fs::create_dir_all(workspace.0.join("dir.png")).unwrap();

        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        add_workspace(&db, &workspace.0);

        assert_eq!(
            handle(&get(&workspace.0.join("sample.html")), &db).status(),
            StatusCode::NOT_FOUND,
            "the preview surface is not a file reader"
        );
        assert_eq!(handle(&get(&workspace.0.join("dir.png")), &db).status(), StatusCode::NOT_FOUND);
        assert_eq!(handle(&get(&outsider.0.join("pic.png")), &db).status(), StatusCode::NOT_FOUND);
    }

    /// SVG opened directly is a document: the response must forbid script and
    /// any connection. `<img>` use ignores response CSP, so previews still show.
    #[test]
    fn svg_responses_are_script_isolated() {
        let _home = TestHome::new();
        let scratch = Scratch::new("ccgui-asset-db4");
        let workspace = Scratch::new("ccgui-asset-ws4");
        std::fs::write(
            workspace.0.join("logo.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
        )
        .unwrap();
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
        add_workspace(&db, &workspace.0);

        let response = handle(&get(&workspace.0.join("logo.svg")), &db);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(header_of(&response, "content-type"), Some("image/svg+xml"));
        let csp = header_of(&response, "content-security-policy").expect("SVG needs a CSP");
        assert!(csp.contains("default-src 'none'"), "{csp}");
        assert!(csp.contains("sandbox"), "{csp}");
    }

    #[test]
    fn malformed_requests_are_rejected() {
        let _home = TestHome::new();
        let scratch = Scratch::new("ccgui-asset-db5");
        let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();

        let bad_escape = Request::builder()
            .method(Method::GET)
            .uri("/D%3A%5Cproj%5Cpic%2zip.png")
            .body(Vec::new())
            .unwrap();
        assert_eq!(handle(&bad_escape, &db).status(), StatusCode::BAD_REQUEST);

        let post = Request::builder()
            .method(Method::POST)
            .uri("/D%3A%5Cproj%5Cpic.png")
            .body(Vec::new())
            .unwrap();
        assert_eq!(handle(&post, &db).status(), StatusCode::METHOD_NOT_ALLOWED);

        // Nothing at all.
        assert_eq!(handle(&get(&PathBuf::from("")), &db).status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn percent_decode_keeps_spaces_and_non_ascii() {
        assert_eq!(percent_decode("D%3A%5Cmy%20pic.png").unwrap(), b"D:\\my pic.png");
        assert_eq!(percent_decode("%E6%88%91.png").unwrap(), "我.png".as_bytes());
        assert!(percent_decode("%zz").is_none());
        assert!(percent_decode("%4").is_none());
    }
}
