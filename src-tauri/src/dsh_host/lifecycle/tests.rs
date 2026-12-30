use super::super::trust::{load_credentials, origin_trusted, store_credentials, HostCredentials};
use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn only_our_own_child_is_ever_restarted() {
    let live = ProbeOutcome::Live(json!({}));
    assert_eq!(ensure_action(&live, false), EnsureAction::Adopt);
    assert_eq!(ensure_action(&live, true), EnsureAction::Adopt);
    // Nothing listening: spawn, or replace our own hung child.
    let down = ProbeOutcome::Down("refused".into());
    assert_eq!(ensure_action(&down, false), EnsureAction::Spawn);
    assert_eq!(ensure_action(&down, true), EnsureAction::RestartOwn);
    // Something else answers (401, or not a DSH at all): never ours to
    // kill — report the port as occupied.
    for answered in [
        ProbeOutcome::Unauthorized,
        ProbeOutcome::Answered("HTTP 404".into()),
    ] {
        assert!(matches!(
            ensure_action(&answered, false),
            EnsureAction::Occupied(_)
        ));
        assert_eq!(ensure_action(&answered, true), EnsureAction::RestartOwn);
    }
}

/// Scratch HOME so stored credentials land in a temp app home.
struct ScratchHome {
    dir: PathBuf,
    previous: Option<std::ffi::OsString>,
    _lock: parking_lot::MutexGuard<'static, ()>,
}

impl ScratchHome {
    fn new() -> Self {
        let lock = crate::paths::HOME_ENV_LOCK.lock();
        let dir = std::env::temp_dir().join(format!("ccgui-dsh-home-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".ccgui-next")).unwrap();
        let previous = std::env::var_os("HOME");
        std::env::set_var("HOME", &dir);
        Self {
            dir,
            previous,
            _lock: lock,
        }
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        match &self.previous {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Another program on the DSH port (401 for everyone): ensure must report
/// the port as occupied, leave the program running, and never hand it the
/// stored BrowserAuth cookie.
#[tokio::test]
async fn foreign_listener_is_reported_untouched_and_never_sees_the_cookie() {
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let _home = ScratchHome::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let saw_cookie = Arc::new(AtomicBool::new(false));
    let (server_hits, server_cookie) = (Arc::clone(&hits), Arc::clone(&saw_cookie));
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 8192];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            server_hits.fetch_add(1, Ordering::SeqCst);
            if request.contains("\r\ncookie:") {
                server_cookie.store(true, Ordering::SeqCst);
            }
            let _ = socket
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
        }
    });

    let origin = format!("http://127.0.0.1:{port}");
    store_credentials(
        &origin,
        HostCredentials {
            cookie: "dsh-auth-secret=1".into(),
            launch_token: "token".into(),
        },
    );
    assert!(load_credentials(&origin).is_some(), "credentials staged");
    let settings = AppSettings {
        dsh_host: Some("127.0.0.1".into()),
        dsh_port: Some(port),
        ..AppSettings::default()
    };
    let state = DshHostState::default();

    let error = ensure_host(&state, &settings).await.unwrap_err();
    assert!(error.contains("占用"), "{error}");
    assert!(hits.load(Ordering::SeqCst) > 0, "the port was probed");
    assert!(
        !saw_cookie.load(Ordering::SeqCst),
        "cookie leaked to a foreign listener"
    );
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok(),
        "the foreign listener must keep running"
    );
    assert!(lock(&state.spawned).is_none(), "nothing was spawned");
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn interrupted_startup_drops_its_child_and_withdraws_trust() {
    let home = ScratchHome::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cfg = HostConfig::from(&AppSettings {
        dsh_port: Some(port),
        ..AppSettings::default()
    });
    let state = DshHostState::default();
    let mut command = tokio::process::Command::new("sh");
    // A real process is needed to check the drop path before readiness.
    // The stub has no network or CLI access and finishes on its own.
    command
        .current_dir(&home.dir)
        .args(["-c", ": > started; sleep 0.5; : > survived"]);
    {
        let start = start_host(&state, &cfg, "sh", command, Duration::from_secs(5));
        tokio::pin!(start);
        tokio::select! {
            result = &mut start => panic!("unexpected startup result: {result:?}"),
            _ = listener.accept() => {}
        }
        tokio::time::timeout(Duration::from_secs(3), async {
            while !home.dir.join("started").exists() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(origin_trusted(&cfg.origin));
    }
    sleep(Duration::from_millis(750)).await;
    assert!(
        !home.dir.join("survived").exists(),
        "startup child survived cancellation"
    );
    assert!(!origin_trusted(&cfg.origin));
    assert!(state.spawned_origin().is_none());
}

#[test]
fn interrupted_startup_diagnostics_never_include_the_launch_token() {
    let output =
        Mutex::new("dsh web: http://localhost/?token=fixture-only\nbind failed\n".to_string());
    let diagnostic = startup_output(&output);
    assert!(!diagnostic.contains("fixture-only"));
    assert!(diagnostic.contains("bind failed"));
}

#[cfg(unix)]
#[tokio::test]
async fn failed_startup_revokes_trust_on_child_exit_and_on_timeout() {
    use axum::{http::StatusCode, Router};
    let home = ScratchHome::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cfg = HostConfig::from(&AppSettings {
        dsh_port: Some(port),
        ..AppSettings::default()
    });
    let app = Router::new().fallback(|| async { StatusCode::UNAUTHORIZED });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let state = DshHostState::default();
    for (script, timeout, message) in [
        ("exit 7", Duration::from_secs(4), "立即退出"),
        ("sleep 10", Duration::ZERO, "401"),
    ] {
        // Local stubs cover early exit and a live child that never becomes ready.
        let mut command = tokio::process::Command::new("sh");
        command.current_dir(&home.dir).args(["-c", script]);
        let error = start_host(&state, &cfg, "sh", command, timeout)
            .await
            .unwrap_err();
        assert!(error.contains(message), "{error}");
        assert!(!origin_trusted(&cfg.origin));
        assert!(state.spawned_origin().is_none());
    }
    server.abort();
}

#[tokio::test]
async fn stop_waits_for_startup_before_reporting_the_port_as_down() {
    let state = DshHostState::default();
    let starting = state.ensure.lock().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = HostConfig::from(&AppSettings {
        dsh_port: Some(listener.local_addr().unwrap().port()),
        ..AppSettings::default()
    });
    let stop = stop_host(&state, &cfg);
    tokio::pin!(stop);
    tokio::select! {
        biased;
        _ = &mut stop => panic!("stop completed while startup was still pending"),
        _ = listener.accept() => panic!("stop probed before startup released ownership"),
        _ = sleep(Duration::from_millis(100)) => {}
    }
    drop(starting);
    drop(listener);
    assert!(tokio::time::timeout(Duration::from_secs(4), stop)
        .await
        .unwrap()
        .is_ok());
}
