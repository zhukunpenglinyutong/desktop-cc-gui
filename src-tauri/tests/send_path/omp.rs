use super::*;

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn omp_send_uses_persisted_tier_and_model_without_touching_cli_config() {
    // On Windows `dirs::home_dir()` ignores `HOME`, so running this integration
    // test would write into the real user's `~/.ccgui-next/settings.json`.
    if cfg!(not(unix)) {
        return;
    }
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap());
    let home = temp_home("omp-tier");
    std::fs::create_dir_all(home.join(".ccgui-next")).unwrap();
    let bin_dir = home.join("bin");
    let log_dir = home.join("log");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&log_dir).unwrap();
    let script = bin_dir.join("omp");
    // Fake `omp --mode acp` daemon: responds to JSON-RPC handshake, session/new,
    // session/set_config_option, and session/prompt; records launch args and
    // applied model under `log_dir` (never relative cwd).
    let fake_acp = r##"#!/bin/sh
LOG="__LOG__"
printf '%s\n' "$@" > "$LOG/args-$$.txt"
n=0
while IFS= read -r line; do
  prefix=${line%%\"params\":*}
  id=$(printf '%s\n' "$prefix" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s\n' "$prefix" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  [ -z "$id" ] && continue
  case "$method" in
    initialize)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
      ;;
    session/new)
      n=$((n + 1))
      sid="fake-omp-$n"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"%s","configOptions":[]}}\n' "$id" "$sid"
      ;;
    session/set_config_option)
      model=$(printf '%s\n' "$line" | sed -n 's/.*"configId":"model","value":"\([^"]*\)".*/\1/p')
      if [ -n "$model" ]; then
        printf '%s\n' "$model" > "$LOG/last-model.txt"
      fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{"configOptions":[]}}\n' "$id"
      ;;
    session/prompt)
      cp "$LOG/args-$$.txt" "$LOG/last-prompt-args.txt"
      psid=$(printf '%s\n' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ok"}}}}\n' "$psid"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
  esac
done
"##
    .replace("__LOG__", &log_dir.display().to_string());
    std::fs::write(&script, fake_acp).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let (app, events) = build_app(&home);
    let mut settings = ccgui_next_lib::settings::AppSettings::default();
    for (model, tier) in [
        ("openai-codex/gpt-5.4", Some("priority")),
        ("openai-codex/gpt-5.4", Some("default")),
        ("openai-codex/gpt-5.4", None),
        ("openai/gpt-5.4", Some("priority")),
        ("anthropic/claude", Some("priority")),
        ("google/gemini", Some("priority")),
        ("openai-codex/gpt-5.4", Some("priority")),
    ] {
        let _ = std::fs::remove_file(log_dir.join("last-model.txt"));
        let _ = std::fs::remove_file(log_dir.join("last-prompt-args.txt"));
        settings.default_models.insert("omp".into(), model.into());
        settings.omp_openai_service_tier = tier.map(str::to_string);
        ccgui_next_lib::settings::update_app_settings(app.handle().clone(), settings.clone())
            .unwrap();
        events.lock().unwrap().clear();
        engine::send_message(
            app.state(),
            "omp".into(),
            workspace.to_string_lossy().into(),
            None,
            "hi".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None, // send_source
        )
        .await
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if events.lock().unwrap().iter().any(|e| e["kind"] == "done") {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "OMP did not complete");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let text = std::fs::read_to_string(log_dir.join("last-prompt-args.txt")).unwrap();
        let args: Vec<_> = text.lines().collect();
        assert!(
            args.windows(2).any(|a| a == ["--mode", "acp"]),
            "expected ACP daemon launch args: {args:?}"
        );
        let actual_tier = args
            .iter()
            .position(|a| *a == "--service-tier")
            .map(|i| args[i + 1]);
        let expected_tier = if model.starts_with("openai-codex/") {
            tier
        } else {
            None
        };
        assert_eq!(actual_tier, expected_tier, "model {model}");
        let applied_model = std::fs::read_to_string(log_dir.join("last-model.txt")).unwrap();
        assert_eq!(applied_model.trim(), model);
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "delta" && e["data"] == "ok"));
    }
    app.state::<AppState>().omp_daemon.kill_spawned();
    assert!(!home.join(".omp/agent/config.yml").exists());
}

/// Fake `codebuddy`: records the launch stdin frames, parks one
/// AskUserQuestion on `can_use_tool`, records the reply, then finishes with
/// the given result line.
#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn omp_stop_then_mount_waits_for_release() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let home = temp_home("omp-stop");
    let ws = home.join("ws");
    std::fs::create_dir_all(ws.join(".pi/extensions")).unwrap();
    let script = home.join("omp");
    let log = home.join("calls");
    std::fs::write(
        &script,
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/calls"
case "$*" in *rpc-ui*) exit 0;; esac
while IFS= read -r line; do
  prefix=${line%%\"params\":*}
  id=$(printf '%s\n' "$prefix" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s\n' "$prefix" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  printf '%s\n' "$method" >> "$HOME/calls"
  case "$method" in
    initialize) result='{"protocolVersion":1}' ;;
    session/prompt) pending=$id; continue ;;
    session/cancel)
      # Confirm only after the test has started the isolated resume.
      attempts=0
      while [ ! -f "$HOME/finish" ]; do
        attempts=$((attempts + 1))
        [ "$attempts" -le 300 ] || exit 1
        sleep 0.05
      done
      echo cancel-confirmed >> "$HOME/calls"
      id=$pending
      result='{"stopReason":"cancelled"}' ;;
    *) result='{"configOptions":[]}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (app, _events) = build_app(&home);
    assert!(ccgui_next_lib::paths::app_home().starts_with(&home));
    std::fs::create_dir_all(home.join(".ccgui-next")).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", home.display()));
    let send = || {
        engine::send_message(
            app.state(),
            "omp".into(),
            ws.to_string_lossy().into(),
            Some("omp-handoff".into()),
            "local test".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None, // send_source
        )
    };
    let first = send().await.unwrap();
    eventually(|| {
        std::fs::read_to_string(&log)
            .ok()
            .filter(|s| s.contains("session/prompt"))
    })
    .await
    .unwrap();
    assert!(engine::interrupt_run(app.state(), first.run_id)
        .await
        .unwrap());
    app.state::<AppState>()
        .db
        .0
        .lock()
        .execute(
            "INSERT INTO meta(key,value) VALUES('omp_workspace_extensions','1')",
            [],
        )
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(7), async {
        while !app
            .state::<AppState>()
            .processes
            .0
            .lock()
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    let second = send();
    tokio::pin!(second);
    let waiting = tokio::time::timeout(std::time::Duration::from_millis(250), &mut second).await;
    std::fs::write(home.join("finish"), []).unwrap();
    assert!(
        waiting.is_err(),
        "isolated resume must wait for cancellation"
    );
    assert!(
        send().await.is_err(),
        "concurrent attempts must not steal a reservation"
    );
    second.await.unwrap();
    let trace = eventually(|| {
        std::fs::read_to_string(&log)
            .ok()
            .filter(|s| s.contains("rpc-ui"))
    })
    .await
    .expect("isolated OMP session never launched");
    app.state::<AppState>().omp_daemon.kill_spawned();
    let _ = std::fs::remove_dir_all(home);
    let confirmed = trace.find("cancel-confirmed").unwrap();
    let closed = trace.find("session/close").unwrap();
    assert!(
        confirmed < closed && closed < trace.find("rpc-ui").unwrap(),
        "{trace}"
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn omp_workspace_extension_prewarm_leaves_mcp_file_untouched() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let home = temp_home("omp-prewarm");
    let ws = home.join("ws");
    let (app, _) = build_app(&home);
    assert!(ccgui_next_lib::paths::app_home().starts_with(&home));
    std::fs::create_dir_all(home.join(".ccgui-next")).unwrap();
    std::fs::create_dir_all(ws.join(".pi/extensions")).unwrap();
    std::fs::create_dir_all(ws.join(".omp")).unwrap();
    std::fs::create_dir_all(home.join(".omp/agent")).unwrap();
    std::fs::write(
        home.join(".omp/agent/mcp.json"),
        r#"{"mcpServers":{"fixture":{"command":"test-only-no-launch","args":[]}}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".ccgui-next/settings.json"),
        r#"{"mcpLaunchModes":{"omp_user:fixture":"onDemand"}}"#,
    )
    .unwrap();
    app.state::<AppState>()
        .db
        .0
        .lock()
        .execute(
            "INSERT INTO meta(key,value) VALUES('omp_workspace_extensions','1')",
            [],
        )
        .unwrap();
    let file = ws.join(".omp/mcp.json");
    let original = "{\"mcpServers\":{}}\n";
    std::fs::write(&file, original).unwrap();
    engine::prewarm_omp_session(
        app.state(),
        ws.to_string_lossy().into(),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let final_doc = std::fs::read_to_string(file).unwrap();
    let _ = std::fs::remove_dir_all(home);
    assert_eq!(final_doc, original);
}
