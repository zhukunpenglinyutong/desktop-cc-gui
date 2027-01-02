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

#[test]
fn agy_launch_isolates_wsl_channel_falls_back_channel_model_and_gates_gateway_effort() {
    let home = ScratchHome::new();
    let mut config = crate::config::CliConfig::default();
    let section = config.section_mut("agy").unwrap();
    section.providers.insert(
        "gw".into(),
        serde_json::json!({
            "baseUrl": "https://gw.example/v1",
            "apiKey": "sk-local-secret",
            "wireProtocol": "openai",
            "model": "deepseek-r1",
            "models": ["deepseek-r1", "claude-sonnet-4-6", "gemini-3.1-pro-preview"]
        }),
    );
    section.current = Some("gw".into());
    crate::paths::ensure_dirs().unwrap();
    crate::settings::atomic_write(
        &crate::paths::config_path(),
        &serde_json::to_string(&config).unwrap(),
    )
    .unwrap();

    let db = crate::db::Db::open_at(&home.dir.join("app.db")).unwrap();
    let ws = home.dir.join("workspace");
    let ws_str = ws.to_str().unwrap();

    let launch_agy = |model: Option<&str>, effort: Option<&str>, wsl: bool| {
        prepare_launch(
            LaunchPurpose::Send(&db),
            "agy",
            ws_str,
            None,
            "hello".into(),
            Vec::new(),
            None,
            None,
            model.map(str::to_string),
            effort.map(str::to_string),
            None,
            Vec::new(),
            None,
            None,
            None,
            None,
            false,
            wsl,
        )
        .unwrap()
    };

    let envs_of = |launch: &Launch| -> HashMap<String, Option<String>> {
        launch
            .built
            .command
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().to_string(),
                    v.map(|val| val.to_string_lossy().to_string()),
                )
            })
            .collect()
    };
    let args_of = |launch: &Launch| -> Vec<String> {
        launch
            .built
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect()
    };

    // 1. Remote WSL without explicit provider_id must not leak local agy gateway env or model.
    let wsl_launch = launch_agy(None, Some("medium"), true);
    let wsl_envs = envs_of(&wsl_launch);
    assert!(!wsl_envs.contains_key("AGY_LLM_GATEWAY_URL"));
    assert!(!wsl_envs.contains_key("AGY_LLM_GATEWAY_API_KEY"));
    assert_eq!(wsl_launch.req.model, None);

    // 2. Local gateway with empty request/default model falls back to channel `model`,
    // and omits `--effort` for non-Gemini models (`deepseek-r1`).
    let fallback_launch = launch_agy(None, Some("medium"), false);
    assert_eq!(fallback_launch.req.model.as_deref(), Some("deepseek-r1"));
    let fallback_args = args_of(&fallback_launch);
    assert!(fallback_args.windows(2).any(|w| w == ["--model", "deepseek-r1"]));
    assert!(!fallback_args.contains(&"--effort".to_string()));
    let fallback_envs = envs_of(&fallback_launch);
    assert_eq!(
        fallback_envs.get("AGY_LLM_GATEWAY_URL").and_then(|v| v.as_deref()),
        Some("https://gw.example/v1")
    );
    assert!(fallback_envs
        .get("AGY_LLM_GATEWAY_EXTRA_MODELS")
        .and_then(|v| v.as_deref())
        .is_some_and(|v| v.contains("deepseek-r1")));

    // 3. Gateway mode also omits `--effort` for Claude, while keeping it for Gemini.
    let claude_gw = launch_agy(Some("claude-sonnet-4-6"), Some("medium"), false);
    assert!(!args_of(&claude_gw).contains(&"--effort".to_string()));
    let gemini_gw = launch_agy(Some("gemini-3.1-pro-preview"), Some("medium"), false);
    assert!(args_of(&gemini_gw)
        .windows(2)
        .any(|w| w == ["--effort", "medium"]));
}
