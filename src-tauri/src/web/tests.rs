use super::assets::read_scoped_file;
use super::device_gate::{form_field, needs_unlock};
use super::interfaces::{format_ip_label, is_tailscale};
use super::*;
use tokio::sync::oneshot;

#[test]
fn event_subscribers_share_one_serialized_frame() {
    let (tx, mut first) = broadcast::channel(8);
    let mut second = tx.subscribe();
    let emitter = WsEmit { tx };
    let name = "事件\"\\🚀";
    let payload = serde_json::json!([{"text":"hello\n世界".repeat(1024)}]);
    emitter.emit_json(name, &payload.to_string());
    let a = first.try_recv().unwrap();
    let b = second.try_recv().unwrap();
    assert_eq!(a.as_str().as_ptr(), b.as_str().as_ptr());
    assert_eq!(
        a.as_str(),
        serde_json::json!({"type":"event","name":name,"payload":payload}).to_string()
    );
}

struct SettingsHome {
    dir: std::path::PathBuf,
    previous: Option<std::ffi::OsString>,
    _guard: parking_lot::MutexGuard<'static, ()>,
}

impl SettingsHome {
    fn new() -> Self {
        let guard = crate::paths::HOME_ENV_LOCK.lock();
        let dir = std::env::temp_dir().join(format!("ccgui-web-token-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".ccgui-next")).unwrap();
        let previous = std::env::var_os("HOME");
        std::env::set_var("HOME", &dir);
        Self {
            dir,
            previous,
            _guard: guard,
        }
    }

    fn settings_path(&self) -> std::path::PathBuf {
        self.dir.join(".ccgui-next/settings.json")
    }
}

impl Drop for SettingsHome {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn occupied_bridge_port_can_be_retried_after_the_owner_leaves() {
    let ip = std::net::Ipv4Addr::LOCALHOST;
    let (owner, port) = bind_web_listener(ip, 0).await.unwrap();
    assert_ne!(port, 0);
    for _ in 0..2 {
        let error = bind_web_listener(ip, port).await.unwrap_err();
        assert!(error.contains(&port.to_string()));
    }
    drop(owner);
    let (_bridge, bound) = bind_web_listener(ip, port).await.unwrap();
    assert_eq!(bound, port);
}

#[test]
fn token_initialization_leaves_unreadable_settings_untouched() {
    let home = SettingsHome::new();
    let damaged = r#"{"theme":"dark","webAccessToken":"#;
    std::fs::write(home.settings_path(), damaged).unwrap();

    assert!(web_access_settings(false).is_err());
    assert_eq!(
        std::fs::read_to_string(home.settings_path()).unwrap(),
        damaged
    );
}

#[test]
fn token_initialization_and_rotation_preserve_other_settings() {
    let home = SettingsHome::new();
    std::fs::write(
        home.settings_path(),
        r#"{"theme":"dark","customExtra":{"keep":true}}"#,
    )
    .unwrap();

    let (first, changed) = web_access_settings(false).unwrap();
    assert!(changed);
    let first_token = first.web_access_token.unwrap();
    let persisted = std::fs::read_to_string(home.settings_path()).unwrap();
    let (reused, changed) = web_access_settings(false).unwrap();
    assert!(!changed);
    assert_eq!(reused.web_access_token.as_ref(), Some(&first_token));
    assert_eq!(
        std::fs::read_to_string(home.settings_path()).unwrap(),
        persisted
    );

    let (rotated, changed) = web_access_settings(true).unwrap();
    assert!(changed);
    assert_ne!(rotated.web_access_token.as_ref(), Some(&first_token));
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(home.settings_path()).unwrap()).unwrap();
    assert_eq!(
        saved["webAccessToken"].as_str(),
        rotated.web_access_token.as_deref()
    );
    assert_eq!(saved["theme"], "dark");
    assert_eq!(saved["customExtra"]["keep"], true);
}

#[test]
fn token_initialization_propagates_precommit_failure() {
    let home = SettingsHome::new();
    let invalid = r#"{"theme":"dark","ompOpenaiServiceTier":"invalid"}"#;
    std::fs::write(home.settings_path(), invalid).unwrap();

    assert!(web_access_settings(false).is_err());
    assert_eq!(
        std::fs::read_to_string(home.settings_path()).unwrap(),
        invalid
    );
}

#[cfg(windows)]
#[test]
fn token_initialization_propagates_file_write_failure() {
    use std::os::windows::fs::OpenOptionsExt;
    let home = SettingsHome::new();
    let original = r#"{"theme":"dark"}"#;
    std::fs::write(home.settings_path(), original).unwrap();
    // Permit reads but deny replacement of the destination file.
    let _file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(home.settings_path())
        .unwrap();

    assert!(web_access_settings(false).is_err());
    assert_eq!(
        std::fs::read_to_string(home.settings_path()).unwrap(),
        original
    );
}

#[test]
fn token_initialization_keeps_a_committed_token_despite_apply_warnings() {
    let home = SettingsHome::new();
    std::fs::write(
        home.settings_path(),
        r#"{"claudeBin":"/missing/ccgui-test-binary"}"#,
    )
    .unwrap();

    let (settings, changed) = web_access_settings(false).unwrap();
    assert!(changed);
    assert_eq!(
        crate::settings::read_settings().unwrap().web_access_token,
        settings.web_access_token
    );
}

fn device(approved_at: Option<i64>) -> WebDevice {
    WebDevice {
        id: "d".into(),
        user_agent: String::new(),
        created_at: 0,
        last_seen_at: 0,
        approved_at,
        name: None,
    }
}

#[test]
fn conditional_bridge_take_never_removes_a_replacement() {
    let state = WebAccessState::default();
    let running = |token: &str| Running {
        info: WebAccessInfo {
            url: format!("http://127.0.0.1/?token={token}"),
            port: 1420,
            token: token.to_string(),
            lan_ip: "127.0.0.1".to_string(),
            available_ips: Vec::new(),
        },
        emit_id: 1,
        shutdown: None,
    };

    *state.inner.lock() = Some(running("new-owner"));
    assert!(state.take_if_token("old-owner").is_none());
    assert_eq!(state.bridge_port(), Some(1420));
    assert!(state.take_if_token("new-owner").is_some());
    assert!(state.bridge_port().is_none());
}

#[tokio::test]
async fn bridge_candidate_cannot_be_adopted_before_its_owner_rolls_back() {
    let state = Arc::new(WebAccessState::default());
    *state.inner.lock() = Some(Running {
        info: WebAccessInfo {
            url: "http://127.0.0.1/?token=candidate".into(),
            port: 1420,
            token: "candidate".into(),
            lan_ip: "127.0.0.1".into(),
            available_ips: Vec::new(),
        },
        emit_id: 1,
        shutdown: None,
    });
    let owner = state.lock_transition().await;
    let contender_state = Arc::clone(&state);
    let contender = tokio::spawn(async move {
        let _transition = contender_state.lock_transition().await;
        contender_state.bridge_port()
    });

    tokio::task::yield_now().await;
    assert!(
        !contender.is_finished(),
        "the candidate is not adoptable yet"
    );
    assert!(state.take_if_token("candidate").is_some());
    drop(owner);

    assert_eq!(
        contender.await.unwrap(),
        None,
        "the later adopter sees the rolled-back state"
    );
}

/// The relay path answers to the device list, never to the switch: an
/// approved device walks in with the switch off, and an unapproved one is
/// asked to pair. The LAN keeps upstream's model (the token is the gate,
/// so there is nothing to unlock there).
#[test]
fn gate_locks_the_relay_path_by_approval_not_by_the_switch() {
    assert!(
        !needs_unlock(false, None),
        "LAN keeps upstream's model: the token URL is enough"
    );
    assert!(
        !needs_unlock(false, Some(&device(None))),
        "a LAN browser is never asked to pair"
    );
    assert!(needs_unlock(true, None), "a relay device must pair first");
    assert!(
        needs_unlock(true, Some(&device(None))),
        "a relay device that never unlocked is still asked"
    );
    assert!(
        !needs_unlock(true, Some(&device(Some(42)))),
        "an approved device connects with the switch off as well"
    );
}

/// Through the relay the device approval is the credential and the phone
/// URL carries no token, so the token is never asked for there — while a
/// shipped URL must keep working on the LAN, switch or no switch.
///
/// The peer address is half the test: only the desktop's own relay client
/// dials the bridge on loopback, so a LAN browser writing the header
/// itself must not be able to opt out of the token.
#[test]
fn token_is_waived_only_for_relayed_traffic() {
    let check = |headers: &axum::http::HeaderMap, peer: &str| {
        token_required(headers, format!("{peer}:1234").parse().unwrap())
    };
    // Relayed: no token, from the loopback peer the relay client dials from.
    assert!(!check(&relay_headers(), "127.0.0.1"));
    // Everything else still carries it — a LAN browser writing our own
    // header from a LAN address included.
    assert!(check(&axum::http::HeaderMap::new(), "127.0.0.1"));
    assert!(check(&axum::http::HeaderMap::new(), "192.168.1.6"));
    assert!(check(&relay_headers(), "192.168.1.6"));
}

fn relay_headers() -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        crate::relay::VIA_HEADER,
        axum::http::HeaderValue::from_static("relay"),
    );
    headers
}

#[test]
fn form_field_reads_the_posted_key() {
    assert_eq!(
        form_field("key=ABCD2345&other=1", "key").as_deref(),
        Some("ABCD2345")
    );
    assert_eq!(form_field("key=a+b%2C", "key").as_deref(), Some("a b,"));
    assert_eq!(form_field("other=1", "key"), None);
}

#[test]
fn tailscale_detection_identifies_cgnat_and_named_interfaces() {
    let ts_ip: std::net::Ipv4Addr = "100.101.102.103".parse().unwrap();
    let normal_ip: std::net::Ipv4Addr = "192.168.1.10".parse().unwrap();
    let loopback_ip: std::net::Ipv4Addr = "127.0.0.1".parse().unwrap();

    assert!(is_tailscale(&ts_ip, None));
    assert!(is_tailscale(&normal_ip, Some("Tailscale")));
    assert!(is_tailscale(&normal_ip, Some("tailscale0")));
    assert!(!is_tailscale(&normal_ip, Some("Ethernet")));
    assert!(!is_tailscale(&normal_ip, None));

    assert_eq!(format_ip_label(&loopback_ip, None), "127.0.0.1 (Localhost)");
    // CGNAT-only match is labeled CGNAT (could be an ISP range); a
    // Tailscale-named adapter keeps its real name in the label.
    assert_eq!(format_ip_label(&ts_ip, None), "100.101.102.103 (CGNAT)");
    assert_eq!(
        format_ip_label(&ts_ip, Some("Tailscale")),
        "100.101.102.103 (Tailscale)"
    );
    assert_eq!(
        format_ip_label(&normal_ip, Some("Wi-Fi")),
        "192.168.1.10 (Wi-Fi)"
    );
}

#[test]
fn available_lan_ips_always_includes_loopback() {
    let ips = available_lan_ips();
    assert!(!ips.is_empty());
    assert!(ips.iter().any(|entry| entry.ip == "127.0.0.1"));
}

#[test]
fn token_format_is_valid() {
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    assert_eq!(token.len(), 64);
    assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
}

/// The maintainer's example: `$HOME` on C:, `D:\proj` added as a
/// workspace, its README references `./pic.png`. The web `/file` route is
/// the actual reader in web-access mode, so the test asserts the bytes and
/// MIME it returns — a URL can be right while the request is refused, which
/// is exactly how the earlier URL-only tests stayed green (#1502 review).
#[test]
fn file_route_serves_images_from_workspaces_outside_home() {
    let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let home = SettingsHome::new();
    let scratch = std::env::temp_dir().join(format!("ccgui-scope-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();
    let workspace = scratch.join("proj");
    let outsider = scratch.join("other");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&outsider).unwrap();
    std::fs::write(workspace.join("README.md"), "![示意图](./pic.png)\n").unwrap();
    std::fs::write(workspace.join("pic.png"), png).unwrap();
    std::fs::write(outsider.join("pic.png"), png).unwrap();

    let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name) VALUES('w1', ?1, 'proj')",
            rusqlite::params![workspace.to_string_lossy().to_string()],
        )
        .unwrap();

    let served = read_scoped_file(&workspace.join("pic.png"), &db)
        .expect("a registered workspace image outside $HOME must be served");
    assert_eq!(served.0, png);
    assert_eq!(served.1, "image/png");

    // The old boundary still holds: $HOME serves, credential dirs and
    // the app home never do, and an unauthorized sibling tree stays out.
    let home_png = home.dir.join("home-pic.png");
    std::fs::write(&home_png, png).unwrap();
    assert!(read_scoped_file(&home_png, &db).is_some());
    std::fs::create_dir_all(home.dir.join(".ssh")).unwrap();
    std::fs::write(home.dir.join(".ssh").join("key.png"), png).unwrap();
    assert!(read_scoped_file(&home.dir.join(".ssh").join("key.png"), &db).is_none());
    std::fs::create_dir_all(home.dir.join(".ccgui-next").join("attachments")).unwrap();
    let secret = home
        .dir
        .join(".ccgui-next")
        .join("attachments")
        .join("shot.png");
    std::fs::write(&secret, png).unwrap();
    assert!(read_scoped_file(&secret, &db).is_none());
    assert!(read_scoped_file(&outsider.join("pic.png"), &db).is_none());

    let _ = std::fs::remove_dir_all(&scratch);
}

const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

fn scratch_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("{tag}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Directory link for the alias cases (`$HOME` spelled one way, canonically
/// another) and for the app-home-inside-a-grant case. Windows needs either
/// Developer Mode or the symlink privilege; a host that refuses is reported
/// instead of leaving a case that silently proves nothing.
fn directory_link(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }
}

/// The `/file` route used to return whatever sat in an authorized tree, so a
/// script-free `sample.html` next to a granted image came back as
/// `text/html` on the web app's *own* origin: no script in the file needed
/// to matter, the page was simply same-origin with CC GUI. The preview
/// surface only ever asks for images, so everything else is refused.
#[test]
fn file_route_refuses_pages_from_granted_roots() {
    let _home = SettingsHome::new();
    let scratch = scratch_dir("ccgui-scope-pages");
    let grant = scratch.join("grant");
    std::fs::create_dir_all(&grant).unwrap();
    std::fs::write(grant.join("sample.html"), "<h1>no script here</h1>\n").unwrap();
    std::fs::write(grant.join("pic.png"), PNG).unwrap();
    let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
    db.add_granted_root(&grant.to_string_lossy()).unwrap();

    assert!(
        read_scoped_file(&grant.join("sample.html"), &db).is_none(),
        "a granted page must not be served from the web app's origin"
    );
    assert!(read_scoped_file(&grant.join("pic.png"), &db).is_some());

    let _ = std::fs::remove_dir_all(&scratch);
}

/// The web reader shares `files::read_scoped_image`, so the same hole the
/// desktop protocol had shows up here: a `pic.png` symlink to a text file
/// used to come back as 200 `image/png` with the text bytes. The target's
/// own type decides now, and a link out of the granted tree stays out.
#[test]
fn file_route_judges_a_link_by_its_target() {
    let _home = SettingsHome::new();
    let scratch = scratch_dir("ccgui-scope-link");
    let grant = scratch.join("grant");
    let outsider = scratch.join("other");
    std::fs::create_dir_all(&grant).unwrap();
    std::fs::create_dir_all(&outsider).unwrap();
    std::fs::write(grant.join("pic.png"), PNG).unwrap();
    std::fs::write(grant.join("note.txt"), "plain text, not an image").unwrap();
    std::fs::write(outsider.join("secret.png"), PNG).unwrap();
    let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
    db.add_granted_root(&grant.to_string_lossy()).unwrap();

    if !file_link(&grant.join("pic.png"), &grant.join("alias.png"))
        || !file_link(&grant.join("note.txt"), &grant.join("text.png"))
        || !file_link(&outsider.join("secret.png"), &grant.join("away.png"))
    {
        eprintln!("skipped: this host does not allow file symlinks");
        let _ = std::fs::remove_dir_all(&scratch);
        return;
    }

    let alias =
        read_scoped_file(&grant.join("alias.png"), &db).expect("a linked image still serves");
    assert_eq!(alias.0, PNG);
    assert_eq!(alias.1, "image/png");
    assert!(
        read_scoped_file(&grant.join("text.png"), &db).is_none(),
        "a link to text must not be served as an image"
    );
    assert!(
        read_scoped_file(&grant.join("away.png"), &db).is_none(),
        "a link out of the granted tree must stay out"
    );

    let _ = std::fs::remove_dir_all(&scratch);
}

/// Windows needs Developer Mode or the symlink privilege; a host that
/// refuses is reported by the caller instead of proving nothing.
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

/// macOS hands out `/var/...` for `$HOME` while the canonical path is
/// `/private/var/...`. The request path was canonicalized but `$HOME` was
/// not, so an ordinary home image was refused — the failure the reviewer
/// saw when `web.rs:1606` ran on its own. Both sides are canonical now.
#[test]
fn file_route_compares_the_canonical_home_not_its_configured_spelling() {
    let _home = SettingsHome::new();
    let scratch = scratch_dir("ccgui-scope-alias");
    let real_home = scratch.join("real-home");
    std::fs::create_dir_all(&real_home).unwrap();
    std::fs::write(real_home.join("pic.png"), PNG).unwrap();
    let link_home = scratch.join("home-link");
    assert!(
        directory_link(&real_home, &link_home),
        "this host cannot create a directory link, so the alias case cannot run"
    );
    // HOME still points at the link (the guard in `_home` is what restores it).
    std::env::set_var("HOME", &link_home);
    let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();

    // The file commands canonicalize what the webview asks for, so the
    // request names the real directory while `$HOME` names the link.
    assert!(
        read_scoped_file(&real_home.join("pic.png"), &db).is_some(),
        "a home image reached through the canonical path must still be served"
    );

    let _ = std::fs::remove_dir_all(&scratch);
}

/// A workspace registered from another host (`meta.wsl`) names a directory
/// on *that* host. The same spelling exists here, and the record used to
/// authorize it, so `/file` served local images out of a folder the user
/// never granted. Granting the local directory explicitly still works, and
/// revoking it takes the access away again.
#[test]
fn file_route_ignores_remote_workspace_records() {
    let _home = SettingsHome::new();
    let scratch = scratch_dir("ccgui-scope-remote");
    let local = scratch.join("proj");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("pic.png"), PNG).unwrap();
    let pic = local.join("pic.png");

    let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
    db.0.lock()
        .execute(
            "INSERT INTO workspaces(id, path, name, meta) VALUES('w1', ?1, 'proj', ?2)",
            rusqlite::params![
                local.to_string_lossy().to_string(),
                r#"{"wsl":{"hostId":"h1","distro":"Ubuntu"}}"#
            ],
        )
        .unwrap();

    assert!(
        read_scoped_file(&pic, &db).is_none(),
        "远程工作区记录不能授权本机同名目录"
    );
    db.add_granted_root(&local.to_string_lossy()).unwrap();
    assert!(
        read_scoped_file(&pic, &db).is_some(),
        "另行授予本地目录权限后应可读"
    );
    db.remove_granted_root(&local.to_string_lossy()).unwrap();
    assert!(
        read_scoped_file(&pic, &db).is_none(),
        "撤销本地权限后应再次拒绝"
    );

    let _ = std::fs::remove_dir_all(&scratch);
}

/// The app data dir can be a directory link into a granted tree (or a
/// portable `appHome` can live under one). Comparing the configured
/// spelling of the app home missed it entirely; deny roots are canonical and
/// checked before any allow root, so the real directory stays refused.
#[test]
fn file_route_refuses_the_app_home_reached_through_a_link() {
    let home = SettingsHome::new();
    let scratch = scratch_dir("ccgui-scope-apphome");
    let grant = scratch.join("grant");
    let appdata = grant.join("ccgui-data");
    std::fs::create_dir_all(&appdata).unwrap();
    std::fs::write(appdata.join("banner.png"), PNG).unwrap();
    let db = crate::db::Db::open_at(&scratch.join("app.db")).unwrap();
    db.add_granted_root(&grant.to_string_lossy()).unwrap();

    std::fs::remove_dir_all(home.dir.join(".ccgui-next")).unwrap();
    assert!(
        directory_link(&appdata, &home.dir.join(".ccgui-next")),
        "this host cannot create a directory link, so the app-home case cannot run"
    );

    assert!(
        read_scoped_file(&appdata.join("banner.png"), &db).is_none(),
        "the app home stays denied even when its real directory is under a granted root"
    );

    let _ = std::fs::remove_dir_all(&scratch);
}

#[tokio::test]
async fn stop_releases_the_listener_before_a_same_port_restart() {
    let ip = std::net::Ipv4Addr::LOCALHOST;
    let (mut listener, port) = bind_web_listener(ip, 0).await.unwrap();
    for _ in 0..32 {
        let server = BridgeServer::spawn(listener, Router::new(), watch::channel(false).0);
        tokio::task::yield_now().await;
        server.stop().await;
        (listener, _) = bind_web_listener(ip, port).await.unwrap();
    }
}

#[test]
fn custom_token_round_trips_in_the_native_bridge_url() {
    let token = "plus+hash#amp&percent%20";
    let url = bridge_url("127.0.0.1", 14200, token).unwrap();
    let parsed = tauri::Url::parse(&url).unwrap();
    assert_eq!(parsed.query_pairs().count(), 1);
    assert_eq!(parsed.query_pairs().next().unwrap().1, token);
    assert_eq!(parsed.fragment(), None);
}

#[tokio::test]
async fn stop_or_reader_exit_releases_a_blocked_socket_writer() {
    for stop_bridge in [false, true] {
        let (shutdown, stop) = watch::channel(false);
        let (close_reader, closed) = oneshot::channel::<()>();
        let (entered, started) = oneshot::channel();
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(1).await.unwrap();
        let connection = tokio::spawn(drive_socket(
            stop,
            async move {
                let _ = closed.await;
            },
            async move {
                entered.send(()).unwrap();
                let _ = tx.send(2).await;
            },
        ));
        started.await.unwrap();
        if stop_bridge {
            shutdown.send(true).unwrap();
        } else {
            close_reader.send(()).unwrap();
        }
        tokio::time::timeout(std::time::Duration::from_secs(1), connection)
            .await
            .unwrap()
            .unwrap();
        assert!(rx.is_closed());
        assert_eq!(rx.recv().await, Some(1));
        assert_eq!(rx.recv().await, None);
    }
}

#[tokio::test]
async fn stopping_bridge_cancels_pending_http_handlers() {
    use tokio::io::AsyncWriteExt;
    let (listener, port) = bind_web_listener(std::net::Ipv4Addr::LOCALHOST, 0)
        .await
        .unwrap();
    let (entered, mut started) = mpsc::channel(1);
    let router = Router::new().route(
        "/pending",
        post(move || async move {
            entered.send(()).await.unwrap();
            std::future::pending::<String>().await
        }),
    );
    let server = BridgeServer::spawn(listener, router, watch::channel(false).0);
    let mut client = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    client
        .write_all(b"POST /pending HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n")
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), started.recv())
        .await
        .unwrap()
        .unwrap();
    server.stop().await;
    tokio::time::timeout(std::time::Duration::from_secs(1), started.recv())
        .await
        .expect("a pending handler still owns the sender after stop");
}

#[test]
fn export_chunks_preserve_unicode_and_bound_large_frames() {
    let snapshot = format!("{}{}", "x".repeat(262143), "中文🙂\"".repeat(1_800_000));
    let parts: Vec<_> = export_chunks(&snapshot).collect();
    assert!(snapshot.len() > 16 << 20);
    assert!(parts
        .iter()
        .all(|part| json!({"payload":part}).to_string().len() < 16 << 20));
    assert_eq!(parts.concat(), snapshot);
}

#[test]
fn chunked_export_frames_roundtrip_filtered_messages_end_to_end() {
    let messages = vec![
        crate::history::Message {
            seq: 1,
            compact_command_seq: None,
            assistant_phase: None,
            role: "user".into(),
            text: "请分析以下日志 中文🙂".into(),
            ts: Some("1700000000000".into()),
            path: None,
            tool_call_id: None,
            args: None,
            result: None,
            todos: None,
            usage: None,
            model: None,
            effort: None,
            duration_ms: None,
            images: vec!["ccgui-image:abc.png".into(), "ccgui-image:def.png".into()],
        },
        crate::history::Message {
            seq: 2,
            compact_command_seq: None,
            assistant_phase: None,
            role: "thinking".into(),
            text: "secret reasoning".into(),
            ts: None,
            path: None,
            tool_call_id: None,
            args: None,
            result: None,
            todos: None,
            usage: None,
            model: None,
            effort: None,
            duration_ms: None,
            images: vec![],
        },
        crate::history::Message {
            seq: 3,
            compact_command_seq: None,
            assistant_phase: None,
            role: "tool".into(),
            text: "read".into(),
            ts: None,
            path: Some("src/main.rs".into()),
            tool_call_id: Some("call-1".into()),
            args: Some(json!({"path": "src/main.rs"})),
            result: Some(Value::String("测".repeat(10_010))),
            todos: None,
            usage: Some(json!({"input_tokens": 100})),
            model: None,
            effort: None,
            duration_ms: None,
            images: vec![],
        },
        crate::history::Message {
            seq: 4,
            compact_command_seq: None,
            assistant_phase: None,
            role: "assistant".into(),
            text: "最终结论：".to_string() + &"数据块".repeat(95_000),
            ts: None,
            path: None,
            tool_call_id: None,
            args: None,
            result: None,
            todos: None,
            usage: None,
            model: Some("gpt-5".into()),
            effort: None,
            duration_ms: None,
            images: vec![],
        },
    ];
    let args = json!({"includeTools": true, "includeThinking": false, "chunked": true});
    let snapshot = dispatch::export_payload_json(messages, &args).unwrap();
    let req_id = json!(42);
    let mut wire_frames = Vec::new();
    let mut count = 0usize;
    for (index, part) in export_chunks(&snapshot).enumerate() {
        wire_frames.push(
            json!({"type":"exportChunk","id":req_id,"index":index,"payload":part}).to_string(),
        );
        count += 1;
    }
    assert!(count > 1, "snapshot should span multiple chunks");
    wire_frames.push(
        json!({"type":"response","id":req_id,"ok":true,"chunked":true,"chunks":count}).to_string(),
    );

    // Reassemble using the exact transport protocol expectations.
    let mut chunks = Vec::new();
    let mut completed: Option<usize> = None;
    for raw in &wire_frames {
        assert!(raw.len() < 16 << 20);
        let frame: Value = serde_json::from_str(raw).unwrap();
        match frame["type"].as_str() {
            Some("exportChunk") => {
                assert_eq!(frame["id"], req_id);
                assert_eq!(frame["index"].as_u64().unwrap() as usize, chunks.len());
                chunks.push(frame["payload"].as_str().unwrap().to_owned());
            }
            Some("response") => {
                assert_eq!(frame["ok"], true);
                assert_eq!(frame["chunked"], true);
                completed = Some(frame["chunks"].as_u64().unwrap() as usize);
            }
            other => panic!("unexpected frame {other:?}"),
        }
    }
    assert_eq!(completed, Some(chunks.len()));
    let reassembled: Vec<Value> = serde_json::from_str(&chunks.concat()).unwrap();
    assert_eq!(
        reassembled.len(),
        3,
        "thinking row must be filtered before transport"
    );
    assert_eq!(reassembled[0]["images"], json!(["", ""]));
    assert_eq!(
        reassembled[1]["result"].as_str().unwrap().chars().count(),
        10_000
    );
    assert_eq!(reassembled[1]["resultOmitted"], 10);
    assert!(reassembled[1].get("usage").is_none());
    assert!(reassembled[2]["text"]
        .as_str()
        .unwrap()
        .starts_with("最终结论："));
}

#[tokio::test]
async fn send_export_chunks_uses_single_gzip_frame_or_relay_safe_text_chunks() {
    use std::io::Read;

    // 1. Compressible snapshot under 7 MiB sends a single gzip binary frame <= 512 KiB.
    let compressible =
        json!([{"seq": 1, "role": "assistant", "text": "hello world ".repeat(40_000)}]).to_string();
    let (tx, mut rx) = mpsc::channel(16);
    let count = send_export_chunks(
        &tx,
        wire::Encoding::Gzip,
        &json!(7),
        "load_all_session_messages",
        &compressible,
        export_flow::Window::default(),
    )
    .await
    .unwrap();
    assert_eq!(count, 1);
    let Message::Binary(bytes) = rx.recv().await.unwrap() else {
        panic!("expected single compressed binary exportChunk");
    };
    assert!(bytes.len() <= MAX_RELAY_BINARY_EXPORT_BYTES);
    let mut decoded = String::new();
    flate2::read::GzDecoder::new(bytes.as_ref())
        .read_to_string(&mut decoded)
        .unwrap();
    let frame: Value = serde_json::from_str(&decoded).unwrap();
    assert_eq!(frame["type"], "exportChunk");
    assert_eq!(frame["id"], 7);
    assert_eq!(frame["index"], 0);
    assert_eq!(frame["payload"].as_str().unwrap(), compressible);

    // 2. Oversized snapshot (>7 MiB) uses pure text 256 KiB chunks (no binary frames)
    // so clients stay on the synchronous text fast-path and every chunk stays under 1 MiB
    // even after relay base64 expansion.
    let quote_heavy = format!("[{}]", "\"\\\"x\\\"\"".repeat(1_200_000));
    assert!(quote_heavy.len() > SINGLE_GZIP_EXPORT_MAX_BYTES);
    let (tx2, mut rx2) = mpsc::channel(128);
    let count2 = send_export_chunks(
        &tx2,
        wire::Encoding::Gzip,
        &json!(8),
        "load_all_session_messages",
        &quote_heavy,
        export_flow::Window::default(),
    )
    .await
    .unwrap();
    assert!(count2 > 20);
    let mut rebuilt = String::with_capacity(quote_heavy.len());
    for expected_index in 0..count2 {
        let Message::Text(raw) = rx2.recv().await.unwrap() else {
            panic!("large snapshot must fall back to pure text chunks");
        };
        // Base64 expands by 4/3; keep every relayed frame safely below Cloudflare Worker's 1 MiB cap.
        let relayed_estimate = raw.len().div_ceil(3) * 4 + 64;
        assert!(
            relayed_estimate < 1024 * 1024,
            "relayed chunk {} bytes reached 1 MiB limit",
            relayed_estimate
        );
        let parsed: Value = serde_json::from_str(raw.as_str()).unwrap();
        assert_eq!(parsed["index"].as_u64().unwrap() as usize, expected_index);
        rebuilt.push_str(parsed["payload"].as_str().unwrap());
    }
    assert_eq!(rebuilt, quote_heavy);
}

#[tokio::test]
async fn slow_export_leaves_room_for_page_reads_and_stops_on_cancel() {
    let request = |kind: &str, id: u64, args: Value| InvokeReq {
        kind: kind.into(),
        cmd: "load_all_session_messages".into(),
        id: json!(id),
        args,
    };
    let mut transfers = export_flow::Transfers::default();
    let window = transfers.begin(&request("invoke", 7, json!({"windowed":true})));
    let other = transfers.begin(&request("invoke", 8, json!({"windowed":true})));
    let (out, mut rx) = mpsc::channel(256);
    let snapshot = "x".repeat(EXPORT_CHUNK_BYTES * 108);
    let id = json!(7);
    let send = send_export_chunks(
        &out,
        wire::Encoding::Legacy,
        &id,
        "load_all_session_messages",
        &snapshot,
        window.clone(),
    );
    tokio::pin!(send);
    // Even with space for the full export, only four chunks may get ahead
    // of the receiver. No timer or simulated network speed is needed here.
    assert!(futures_util::poll!(&mut send).is_pending());
    assert_eq!(rx.len(), 4);
    out.send(Message::Text("page".into())).await.unwrap();
    transfers.control(&request("exportAck", 8, json!({"received":1})));
    assert!(futures_util::poll!(&mut send).is_pending());
    assert_eq!(rx.len(), 5);
    transfers.control(&request("exportAck", 7, json!({"received":2})));
    transfers.control(&request("exportAck", 7, json!({"received":1})));
    assert!(futures_util::poll!(&mut send).is_pending());
    assert_eq!(rx.len(), 7);
    for _ in 0..4 {
        rx.try_recv().unwrap();
    }
    assert_eq!(rx.try_recv().unwrap(), Message::Text("page".into()));
    transfers.control(&request("exportCancel", 7, Value::Null));
    assert!(send.await.is_none());
    window.cancelled().await;
    let cancelled = other.cancelled();
    tokio::pin!(cancelled);
    assert!(futures_util::poll!(&mut cancelled).is_pending());
    drop(transfers);
    cancelled.await;
}
