use super::*;

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_rechecks_engine_and_directory_grants() {
    use ccgui_next_lib::config::{set_engine_enabled, LOCAL_PROVIDER_ID};
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        "printf '%s\\n' \"$@\" > launch-args\n",
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "read -r next\n",
    ]
    .concat();
    let (app, events, workspace) = fake_claude_app("parked-grants", &body);
    let home = workspace.parent().unwrap();
    assert_eq!(ccgui_next_lib::paths::app_home(), home.join(".ccgui-next"));
    std::fs::create_dir_all(home.join(".ccgui-next")).unwrap();
    let state = app.state::<AppState>();
    let send = |session| {
        engine::send_message(
            app.state(),
            "claude".into(),
            workspace.to_string_lossy().into(),
            session,
            "go".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            Some("auto".into()),
            Some(LOCAL_PROVIDER_ID.into()),
            None,
            None,
            None,
            None, // send_source
        )
    };
    let mut run = send(None).await.unwrap().run_id;
    eventually(|| position(&events, "done"))
        .await
        .expect("done");
    set_engine_enabled(app.state(), "claude".into(), false).unwrap();
    let disabled = send(Some("bg-1".into())).await;
    set_engine_enabled(app.state(), "claude".into(), true).unwrap();
    assert!(matches!(disabled, Err(e) if e.contains("disabled")));
    assert!(state.processes.is_awaiting_followup(&run));

    let extra = home.join("extra");
    std::fs::create_dir_all(&extra).unwrap();
    let path = extra.to_str().unwrap();
    for granted in [true, false] {
        if granted {
            state.db.add_granted_root(path).unwrap();
        } else {
            state.db.remove_granted_root(path).unwrap();
        }
        let next = send(Some("bg-1".into())).await.unwrap().run_id;
        assert_ne!(next, run);
        eventually(|| state.processes.is_awaiting_followup(&next).then_some(()))
            .await
            .expect("replacement parked");
        let args = std::fs::read_to_string(workspace.join("launch-args")).unwrap();
        assert_eq!(args.lines().any(|arg| arg == path), granted);
        run = next;
    }
    let _ = engine::interrupt_run(app.state(), run).await;
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn default_settings_reuse_parked_claude_process() {
    let _env_guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "read -r next\nprintf '%s\\n' \"$next\" > reply.json\n",
        "echo '{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[]}'\n",
        APPROVAL_RESULT,
    ]
    .concat();
    let (app, events, run, workspace) = start_approval_run("default-followup", &body, "auto").await;
    eventually(|| position(&events, "done"))
        .await
        .expect("done");
    let next = engine::send_message(
        app.state(),
        "claude".into(),
        workspace.to_string_lossy().into(),
        Some("bg-1".into()),
        "continue".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        Some("auto".into()),
        None,
        None,
        None,
        None,
        None, // send_source
    )
    .await
    .unwrap();
    assert_ne!(next.run_id, run);
    assert!(!engine::interrupt_run(app.state(), run).await.unwrap());
    let line = eventually(|| recorded_reply(&workspace)).await.unwrap();
    assert!(line["message"]["content"].to_string().contains("continue"));
    eventually(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["runId"] == next.run_id && e["kind"] == "done")
            .then_some(())
    })
    .await
    .expect("empty reply must settle the new turn");
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_routes_to_current_channel_and_workspace() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        "printf '%s %s %s\\n' \"$$\" \"$ANTHROPIC_BASE_URL\" \"$prompt\" >> received\n",
        APPROVAL_INIT, APPROVAL_BACKGROUND_TASK, APPROVAL_RESULT,
        "read -r next && printf '%s %s %s\\n' \"$$\" \"$ANTHROPIC_BASE_URL\" \"$next\" >> received\n",
    ].concat();
    let (app, _, ws) = fake_claude_app("channel-change", &body);
    let home = ws.parent().unwrap();
    let config = home.join(".ccgui-next/config.json");
    assert_eq!(ccgui_next_lib::paths::config_path(), config);
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let other = home.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let mut previous = String::new();
    for (id, channel, host, dir) in [
        ("first", "a", "first.example", &ws),
        ("edited", "a", "edited.example", &ws),
        ("switched", "b", "other.example", &ws),
        ("moved", "b", "other.example", &other),
    ] {
        let settings = serde_json::json!({"claude":{"current":channel,"providers":{
            (channel):{"baseUrl":format!("https://{host}"),"model":"same"}
        }}});
        std::fs::write(&config, settings.to_string()).unwrap();
        interject(&app, dir, id, id, None, None).await.unwrap();
        eventually(|| {
            app.state::<AppState>()
                .processes
                .is_awaiting_followup(id)
                .then_some(())
        })
        .await
        .expect("process parked");
        let data = std::fs::read_to_string(dir.join("received")).unwrap();
        let line = data.lines().last().unwrap();
        assert!(line.contains(host) && line.contains(id), "{line}");
        let pid = line.split_whitespace().next().unwrap();
        assert_ne!(pid, previous);
        previous = pid.to_owned();
    }
    engine::interrupt_run(app.state(), "moved".into())
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_validates_images_before_replacement() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        "echo $$ >> launches\n",
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "read -r next && echo \"$next\" > reply.json\n",
        APPROVAL_RESULT,
        "read -r more\n",
    ]
    .concat();
    let (app, events, old, ws) = start_approval_run("parked-images", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    for effort in [None, Some("low")] {
        assert!(interject(
            &app,
            &ws,
            "bad",
            "invalid",
            effort,
            Some(vec!["missing.png".into()])
        )
        .await
        .is_err());
        assert!(app.state::<AppState>().processes.is_awaiting_followup(&old));
    }
    let image = || Some(vec!["data:image/png;base64,iVBORw0KGgo=".into()]);
    interject(&app, &ws, "retry", "valid", Some("medium"), image())
        .await
        .unwrap();
    eventually(|| {
        app.state::<AppState>()
            .processes
            .is_awaiting_followup("retry")
            .then_some(())
    })
    .await
    .unwrap();
    assert!(recorded_reply(&ws).unwrap().to_string().contains("valid"));
    assert_eq!(
        std::fs::read_to_string(ws.join("launches"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    interject(&app, &ws, "low", "changed", Some("low"), image())
        .await
        .unwrap();
    eventually(|| {
        app.state::<AppState>()
            .processes
            .is_awaiting_followup("low")
            .then_some(())
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(ws.join("launches"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    engine::interrupt_run(app.state(), "low".into())
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_settles_before_first_token_and_rejects_parallel_send() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    for (tag, ending) in [
        (
            "early-error",
            r#"echo '{"type":"result","subtype":"error","is_error":true,"result":"failed"}'"#,
        ),
        ("early-eof", "exit 7"),
    ] {
        let body = [
            "echo $$ >> launches\n",
            APPROVAL_INIT,
            APPROVAL_BACKGROUND_TASK,
            APPROVAL_RESULT,
            "read -r next\ntouch received\nwhile [ ! -e release ]; do sleep 0.02; done\n",
            ending,
        ]
        .concat();
        let (app, events, old, ws) = start_approval_run(tag, &body, "auto").await;
        eventually(|| position(&events, "done")).await.unwrap();
        assert_eq!(
            interject(&app, &ws, "turn-a", "hello", None, None)
                .await
                .unwrap(),
            "turn-a"
        );
        eventually(|| ws.join("received").exists().then_some(()))
            .await
            .unwrap();
        assert!(!engine::interrupt_run(app.state(), old).await.unwrap());
        assert_eq!(
            interject(&app, &ws, "turn-b", "other", None, None)
                .await
                .unwrap_err(),
            "CCGUI_FOLLOWUP_CHANGED"
        );
        std::fs::write(ws.join("release"), "").unwrap();
        eventually(|| {
            events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["runId"] == "turn-a" && e["kind"] == "error")
                .then_some(())
        })
        .await
        .expect(tag);
        assert_eq!(
            std::fs::read_to_string(ws.join("launches"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_stop_during_blocked_write_never_resends() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        "echo $$ >> launches\n",
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "dd bs=1 count=1 > started 2>/dev/null\nexec sleep 30\n",
    ]
    .concat();
    let (app, events, old, ws) = start_approval_run("parked-stop", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    let prompt = "x".repeat(512 * 1024);
    let send = interject(&app, &ws, "blocked", &prompt, None, None);
    let stop = async {
        eventually(|| (std::fs::metadata(ws.join("started")).ok()?.len() == 1).then_some(()))
            .await
            .expect("the CLI must have started reading the interjection");
        assert!(app.state::<AppState>().processes.is_awaiting_followup(&old));
        assert!(engine::interrupt_run(app.state(), "bg-1".into())
            .await
            .unwrap());
        let _ = engine::interrupt_run(app.state(), "blocked".into()).await;
    };
    let (sent, _) = tokio::join!(send, stop);
    assert!(sent.is_err());
    assert_eq!(
        std::fs::read_to_string(ws.join("launches"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn parked_claude_broken_pipe_restarts_once_without_cancellation() {
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let body = [
        "printf '%s\\n' \"$prompt\" >> received\n",
        "exec 0<&-\n",
        APPROVAL_INIT,
        APPROVAL_BACKGROUND_TASK,
        APPROVAL_RESULT,
        "exec sleep 30\n",
    ]
    .concat();
    let (app, events, _, ws) = start_approval_run("parked-broken", &body, "auto").await;
    eventually(|| position(&events, "done")).await.unwrap();
    interject(&app, &ws, "fallback", "fresh", None, None)
        .await
        .unwrap();
    eventually(|| {
        app.state::<AppState>()
            .processes
            .is_awaiting_followup("fallback")
            .then_some(())
    })
    .await
    .unwrap();
    let lines = std::fs::read_to_string(ws.join("received")).unwrap();
    assert_eq!(lines.lines().count(), 2);
    assert_eq!(lines.matches("fresh").count(), 1);
    engine::interrupt_run(app.state(), "fallback".into())
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn claude_prediction_reuse_initializes_once_and_honors_handoff_cancellation() {
    use ccgui_next_lib::settings::set_prompt_suggestions;
    let _guard = TestEnv::preserve(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    for (tag, initially_on, disable_during_write, rejected) in [
        ("prediction-on", true, false, false),
        ("prediction-off", false, false, false),
        ("prediction-cancel", true, true, false),
        ("prediction-rejected", true, false, true),
    ] {
        // Read one byte, then block a payload larger than the pipe until
        // the test has finished changing the setting.
        let body = [
            r#"printf '%s\n' "$prompt" > frames
case "$prompt" in
  *initialize*) read -r first; printf '%s\n' "$first" >> frames ;;
esac
"#,
            if rejected {
                r#"echo '{"type":"control_response","response":{"request_id":"ccgui-prompt-suggestions","subtype":"error"}}'
"#
            } else {
                ""
            },
            APPROVAL_INIT,
            APPROVAL_BACKGROUND_TASK,
            APPROVAL_RESULT,
            if initially_on && !rejected {
                r#"read -r pause
read -r configure
printf '%s\n%s\n' "$pause" "$configure" >> frames
"#
            } else {
                ""
            },
            r#"dd bs=1 count=1 > started 2>/dev/null
for i in $(seq 1 500); do
  [ -f release ] && break
  sleep 0.01
done
read -r next
printf '%s%s\n' "$(cat started)" "$next" >> frames
"#,
            if disable_during_write {
                r#"read -r revoked
printf '%s\n' "$revoked" >> frames
"#
            } else {
                ""
            },
            r#"echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
"#,
            APPROVAL_RESULT,
            r#"echo '{"type":"prompt_suggestion","suggestion":"next step"}'
"#,
        ]
        .concat();
        let (app, events, ws) = fake_claude_app(tag, &body);
        assert!(ccgui_next_lib::paths::app_home().starts_with(ws.parent().unwrap()));
        std::fs::create_dir_all(ccgui_next_lib::paths::app_home()).unwrap();
        set_prompt_suggestions(app.handle().clone(), initially_on).unwrap();
        let send = |session, prompt| {
            engine::send_message(
                app.state(),
                "claude".into(),
                ws.to_string_lossy().into(),
                session,
                prompt,
                vec![],
                None,
                None,
                None,
                None,
                Some("auto".into()),
                None,
                None,
                None,
                None,
                Some("user".into()),
            )
        };
        let old = send(None, "go".into()).await.unwrap().run_id;
        eventually(|| position(&events, "done")).await.unwrap();
        assert!(app.state::<AppState>().processes.is_awaiting_followup(&old));
        if !initially_on {
            set_prompt_suggestions(app.handle().clone(), true).unwrap();
        }
        let next = send(Some("bg-1".into()), "x".repeat(256 * 1024));
        let release = async {
            eventually(|| (std::fs::metadata(ws.join("started")).ok()?.len() == 1).then_some(()))
                .await
                .expect("follow-up write started");
            if disable_during_write {
                set_prompt_suggestions(app.handle().clone(), false).unwrap();
            }
            std::fs::write(ws.join("release"), "").unwrap();
        };
        let (result, _) = tokio::join!(next, release);
        let run = result.unwrap().run_id;
        let expected = initially_on && !disable_during_write && !rejected;
        let suggested = || {
            events.lock().unwrap().iter().any(|e| {
                e["runId"] == run
                    && e["kind"] == "prompt_suggestion"
                    && e["data"]["text"] == "next step"
            })
        };
        eventually(|| {
            let finished = app
                .state::<AppState>()
                .processes
                .live_run_ids(std::slice::from_ref(&run))
                .is_empty();
            let done = events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["runId"] == run && e["kind"] == "done");
            (finished && done && (!expected || suggested())).then_some(())
        })
        .await
        .expect("second turn must settle");
        let frames = std::fs::read_to_string(ws.join("frames")).unwrap();
        let kinds: Vec<_> = frames
            .lines()
            .map(|line| {
                let frame: Value = serde_json::from_str(line).unwrap();
                frame["type"].as_str().unwrap().to_owned()
            })
            .collect();
        if initially_on && !rejected {
            let controls: Vec<Value> = frames
                .lines()
                .filter_map(|line| {
                    let frame: Value = serde_json::from_str(line).unwrap();
                    (frame["type"] == "control_request").then(|| frame["request"].clone())
                })
                .collect();
            assert_eq!(controls.len(), 3 + usize::from(disable_during_write));
            assert_eq!(controls[0]["subtype"], "initialize");
            assert_eq!(
                controls[1]["settings"]["env"]["CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION"],
                "false"
            );
            assert_eq!(controls[2]["subtype"], "apply_flag_settings");
            assert_eq!(kinds[1], "user");
            assert_eq!(kinds[4], "user");
            if disable_during_write {
                assert_eq!(
                    controls[3]["settings"]["env"]["CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION"],
                    "false"
                );
            }
        } else if initially_on {
            assert_eq!(kinds, ["control_request", "user", "user"]);
        } else {
            assert_eq!(kinds, ["user", "user"]);
        }
        assert_eq!(suggested(), expected, "{tag}");
    }
}
