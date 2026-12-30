use super::*;

#[cfg(unix)]
#[test]
fn pi_link_and_real_path_sessions_survive_index_and_resume() {
    let home = ScratchHome::new();
    crate::paths::ensure_dirs().unwrap();
    let db = crate::db::Db::open_at(&home.dir.join("app.db")).unwrap();
    let real = home.dir.canonicalize().unwrap().join("real");
    let alias = home.dir.join("link");
    std::fs::create_dir_all(&real).unwrap();
    assert!(crate::plugins::test_support::create_dir_link(&alias, &real));
    let sessions = home.dir.join(".pi/agent/sessions/test");
    std::fs::create_dir_all(&sessions).unwrap();

    for (name, ws) in [("link", &alias), ("real", &real)] {
        let path = ws.to_str().unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id,path,name) VALUES(?1,?2,?1)",
                [name, path],
            )
            .unwrap();
        crate::workspace_extensions::save_pi(&db, name, path, true).unwrap();
        let launch = |id| {
            prepare_launch(
                LaunchPurpose::Send(&db),
                "pi",
                path,
                id,
                String::new(),
                Vec::new(),
                None,
                None,
                None,
                None,
                None,
                Vec::new(),
                None,
                None,
                None,
                None,
                false,
                false,
            )
            .unwrap()
        };
        let first = launch(None);
        assert!(first.req.workspace_extensions);
        let header = serde_json::json!({
            "type": "session", "version": 3, "id": name,
            "timestamp": "2026-12-10T00:00:00.000Z", "cwd": first.req.workspace,
        });
        let user = serde_json::json!({
            "type":"message", "id":"01",
            "message":{"role":"user","content":[{"type":"text","text":"smoke"}]},
        });
        let transcript = sessions.join(format!("2026-12-10_{name}.jsonl"));
        std::fs::write(&transcript, format!("{header}\n{user}\n")).unwrap();
        crate::history::scanner::scan_with(&db, || {}).unwrap();
        let indexed: String = db
            .read()
            .query_row(
                "SELECT workspace_path FROM sessions WHERE engine='pi' AND session_id=?1",
                [name],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(indexed, path);
        let next = launch(Some(name.to_string()));
        assert!(next.req.workspace_extensions);
        assert_eq!(next.req.workspace, real);
        assert_eq!(
            next.req.session_id.as_deref(),
            transcript.canonicalize().unwrap().to_str()
        );
        if name == "real" {
            // An exact real-path registration takes precedence for new
            // transcripts. The authorized alias can still resume this one.
            let mut via_link = first.req;
            via_link.workspace = alias.clone();
            via_link.session_id = Some(name.to_owned());
            assert!(crate::workspace_extensions::approve_pi_launch(
                &db,
                &mut via_link
            ));
            assert_eq!(via_link.session_id, next.req.session_id);
        }
    }
}

pub(super) struct ScratchHome {
    dir: PathBuf,
    previous_home: Option<std::ffi::OsString>,
    previous_profile: Option<std::ffi::OsString>,
    _lock: parking_lot::MutexGuard<'static, ()>,
}

impl ScratchHome {
    pub(super) fn new() -> Self {
        let lock = crate::paths::HOME_ENV_LOCK.lock();
        let dir = std::env::temp_dir().join(format!("ccgui-launch-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let previous_home = std::env::var_os("HOME");
        let previous_profile = std::env::var_os("USERPROFILE");
        std::env::set_var("HOME", &dir);
        std::env::set_var("USERPROFILE", &dir);
        Self {
            dir,
            previous_home,
            previous_profile,
            _lock: lock,
        }
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        match &self.previous_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        match &self.previous_profile {
            Some(value) => std::env::set_var("USERPROFILE", value),
            None => std::env::remove_var("USERPROFILE"),
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn channel_model_reaches_overlay_when_request_has_no_model() {
    let home = ScratchHome::new();
    let mut config = crate::config::CliConfig::default();
    let section = config.section_mut("codebuddy").unwrap();
    section.providers.insert(
        "channel".into(),
        serde_json::json!({"model":"channel-model"}),
    );
    section.current = Some("channel".into());
    crate::paths::ensure_dirs().unwrap();
    crate::settings::atomic_write(
        &crate::paths::config_path(),
        &serde_json::to_string(&config).unwrap(),
    )
    .unwrap();

    let db = crate::db::Db::open_at(&home.dir.join("app.db")).unwrap();
    let launch = prepare_launch(
        LaunchPurpose::Send(&db),
        "codebuddy",
        home.dir.join("workspace").to_str().unwrap(),
        None,
        "hello".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        None,
        Vec::new(),
        None,
        None,
        None,
        None,
        false,
        false,
    )
    .unwrap();
    assert_eq!(launch.req.model, None);
    assert_eq!(launch.built.cleanup_files.len(), 1);
    let overlay: Value =
        serde_json::from_slice(&std::fs::read(&launch.built.cleanup_files[0]).unwrap()).unwrap();
    assert_eq!(overlay["model"], "channel-model");
    assert_eq!(overlay["env"]["CODEBUDDY_MODEL"], "channel-model");
    cleanup_staged_files(&launch.built.cleanup_files);
}

use super::launch::{launch_model_selection, launch_provider_selection, resolve_launch_model};

#[test]
fn channel_default_and_remote_launch_never_inherit_desktop_model() {
    let desktop = "desktop-model".to_string();
    for remote in [false, true] {
        assert_eq!(launch_model_selection(None, Some("channel-b"), remote, Some(&desktop)), None);
        assert_eq!(launch_model_selection(Some(String::new()), Some("channel-b"), remote, Some(&desktop)), None);
        assert_eq!(launch_model_selection(Some("chosen".into()), Some("channel-b"), remote, Some(&desktop)), Some("chosen".into()));
    }
    assert_eq!(launch_model_selection(None, None, true, Some(&desktop)), None);
    assert_eq!(launch_model_selection(None, None, false, Some(&desktop)), Some(desktop));
}

#[test]
fn remote_launch_channel_is_cli_local_unless_explicitly_bound() {
    for id in [None, Some(""), Some("  ")] {
        assert_eq!(launch_provider_selection(id, true), Some(crate::config::LOCAL_PROVIDER_ID));
    }
    assert_eq!(launch_provider_selection(Some("bound"), true), Some("bound"));
    assert_eq!(launch_provider_selection(None, false), None);
}

#[test]
fn remote_claude_without_channel_keeps_remote_aliases_in_launch_args() {
    let native_aliases = HashMap::from([
        ("ANTHROPIC_DEFAULT_OPUS_MODEL".into(), "local-opus".into()),
        ("ANTHROPIC_MODEL".into(), "local-default".into()),
    ]);
    for (selected, expected) in [(Some("opus"), "opus"), (Some("default"), "default")] {
        let selected = launch_model_selection(
            selected.map(str::to_string), None, true, Some(&"desktop-default".to_string()),
        );
        let req = SendRequest {
            session_id: None, workspace: PathBuf::from("."), wsl: true, prompt: "hello".into(),
            prompt_contributions: Vec::new(), native_compact: false, images: Vec::new(),
            model: resolve_launch_model("claude", true, selected, None, &native_aliases),
            effort: None, service_tier: None, permission: None, additional_dirs: Vec::new(),
            provider_id: None, computer_use: None, memory_bot: None, allowed_tools: None, no_tools: false,
            workspace_extensions: false,
        };
        let built = claude::ClaudeEngine::new().build_command(&req, "claude").unwrap();
        let args: Vec<_> = built.command.as_std().get_args()
            .map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(args.windows(2).find(|pair| pair[0] == "--model")
            .map(|pair| pair[1].as_str()), Some(expected));
    }
}

#[test]
fn launch_selection_matrix_across_all_13_engines() {
    let desktop = "desktop-default".to_string();
    let empty_env = HashMap::new();
    for engine in crate::config::ENGINES {
        // Local official inherits the desktop default model.
        assert_eq!(
            launch_model_selection(None, None, false, Some(&desktop)),
            Some(desktop.clone()),
            "{engine} local official must inherit desktop default"
        );
        // Explicit channel never inherits desktop default (local or WSL).
        for wsl in [false, true] {
            assert_eq!(
                launch_model_selection(None, Some("channel-x"), wsl, Some(&desktop)),
                None,
                "{engine} explicit channel must not inherit desktop default (wsl={wsl})"
            );
            assert_eq!(
                launch_model_selection(Some("chosen".into()), Some("channel-x"), wsl, Some(&desktop)),
                Some("chosen".into()),
                "{engine} explicit model must pass through (wsl={wsl})"
            );
            assert_eq!(
                launch_provider_selection(Some("channel-x"), wsl),
                Some("channel-x"),
                "{engine} explicit provider preserved (wsl={wsl})"
            );
        }
        // WSL without explicit provider forces LOCAL_PROVIDER_ID and never inherits desktop default.
        assert_eq!(
            launch_provider_selection(None, true),
            Some(crate::config::LOCAL_PROVIDER_ID),
            "{engine} WSL unset provider must force LOCAL_PROVIDER_ID"
        );
        assert_eq!(
            launch_model_selection(None, None, true, Some(&desktop)),
            None,
            "{engine} WSL unset provider must not inherit desktop default"
        );
        // resolve_launch_model passes non-claude selectors through unchanged.
        if engine != "claude" {
            assert_eq!(
                resolve_launch_model(engine, false, Some("custom/model".into()), None, &empty_env),
                Some("custom/model".into()),
                "{engine} resolve_launch_model passthrough"
            );
        }
    }
}
