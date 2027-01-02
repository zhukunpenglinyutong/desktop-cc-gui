use super::*;
use std::os::unix::fs::PermissionsExt;

// The first ssh invocation receives a private script. Capture it without
// running it. The second invocation plays the app-server on the same pipes.
const SSH: &str = r#"#!/bin/sh
set -e
case "$*" in
  *"umask 077"*) /bin/cat > "$HOME/upload"; exit 0 ;;
  *"wsl.exe"*) printf '%s\n' "$@" > "$HOME/launch" ;;
  *) exit 1 ;;
esac
read -r init
echo '{"id":1,"result":{}}'
read -r config
echo '{"id":2,"result":{"config":{"model_provider":null}}}'
read -r resume
echo '{"id":3,"result":{"modelProvider":"openai","thread":{"id":"remote-thread"},"model":"gpt-5.5","sandbox":{"type":"readOnly"},"approvalPolicy":"never"}}'
read -r turn
printf '%s\n' "$init" "$config" "$resume" "$turn" > "$HOME/requests"
echo '{"id":4,"result":{"turn":{"id":"turn"}}}'
echo '{"method":"turn/completed","params":{"threadId":"remote-thread","turn":{"id":"turn","status":"completed"}}}'
"#;

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn codex_wsl_manual_resume_sets_fast_on_the_remote_turn() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let home = temp_home("codex-wsl");
    let ssh = home.join("ssh");
    std::fs::write(&ssh, SSH).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", &home);
    let (app, events) = build_app(&home);
    assert!(ccgui_next_lib::paths::app_home().starts_with(&home));
    std::fs::create_dir_all(home.join(".ccgui-next")).unwrap();
    std::fs::write(
        home.join(".ccgui-next/settings.json"),
        r#"{"codexServiceTier":"priority"}"#,
    )
    .unwrap();
    let workspace = "wsl://fixture/project";
    let meta = r#"{"wsl":{"host":"fixture.invalid","user":"tester","distro":"Ubuntu",
        "workspace":"~/project","enginePaths":{"codex":"/remote/bin/codex"}}}"#;
    app.state::<AppState>()
        .db
        .0
        .lock()
        .execute(
            "INSERT INTO workspaces(id, path, name, meta) VALUES ('w', ?1, 'remote', ?2)",
            [workspace, meta],
        )
        .unwrap();
    engine::send_message(
        app.state(),
        "codex".into(),
        workspace.into(),
        Some("remote-thread".into()),
        "resume remotely".into(),
        Vec::new(),
        None,
        Some(vec!["assets/图.png".into()]),
        None,
        None,
        Some("manual".into()),
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let script = std::fs::read_to_string(home.join("upload")).unwrap();
    assert!(script.contains("cd ~/project"));
    assert!(script.contains("exec '/remote/bin/codex'"));
    assert!(script.contains("'app-server'") && !script.contains("'exec'"));
    assert!(!script.contains("service_tier="));
    assert!(!script.contains("resume remotely"));
    eventually(|| position(&events, "done").or_else(|| position(&events, "error")))
        .await
        .expect("remote completion");
    assert!(position(&events, "error").is_none(), "{events:?}");
    {
        let events = events.lock().unwrap();
        let first = &events[0];
        assert_eq!(first["kind"], "message");
        assert_eq!(first["sessionId"], "remote-thread");
        assert_eq!(first["data"]["role"], "user");
        assert_eq!(first["data"]["text"], "resume remotely");
        assert_eq!(first["data"]["images"][0], "assets/图.png");
    }
    let state = app.state::<AppState>();
    eventually(|| state.processes.0.lock().unwrap().is_empty().then_some(()))
        .await
        .expect("remote run and session registrations released");
    let launch = std::fs::read_to_string(home.join("launch")).unwrap();
    let script_path = launch
        .split('"')
        .find(|s| s.starts_with("/tmp/ccgui-wsl-"))
        .unwrap();
    let marker = std::env::temp_dir()
        .join(std::path::Path::new(script_path).file_name().unwrap())
        .with_extension("marker");
    assert!(!marker.exists(), "ssh marker left behind");
    let requests = std::fs::read_to_string(home.join("requests")).unwrap();
    let frames: Vec<Value> = requests
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames[0]["method"], "initialize");
    assert_eq!(frames[1]["method"], "config/read");
    assert_eq!(frames[1]["params"]["cwd"], ".");
    assert_eq!(frames[2]["method"], "thread/resume");
    let resume = &frames[2]["params"];
    assert_eq!(resume["threadId"], "remote-thread");
    assert_eq!(resume["cwd"], ".");
    assert_eq!(resume["sandbox"], "read-only");
    assert_eq!(resume["approvalPolicy"], "never");
    assert!(resume.get("serviceTier").is_none());
    assert_eq!(frames[3]["method"], "turn/start");
    let turn = &frames[3]["params"];
    assert_eq!(turn["threadId"], "remote-thread");
    assert_eq!(turn["serviceTier"], "priority");
    assert_eq!(turn["input"][0]["text"], "resume remotely");
    assert_eq!(turn["input"][1]["path"], "assets/图.png");
    drop(app);
    let _ = std::fs::remove_dir_all(home);
}
