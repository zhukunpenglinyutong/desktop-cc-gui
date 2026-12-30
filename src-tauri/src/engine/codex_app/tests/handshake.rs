use super::super::handshake::{sandbox_for, thread_open_request};
use super::ordering::{ack, started, usage_frame, usage_replay};
use super::*;

#[tokio::test]
async fn resume_cumulative_is_a_baseline_even_when_repeated_under_the_new_id() {
    let mut a = usage_frame("previous", 110, 90, 10);
    a["params"]["tokenUsage"]["modelContextWindow"] = json!(1000);
    let mut replay = a.clone();
    replay["params"]["turnId"] = json!("current");
    let events = usage_replay(vec![a.clone()], vec![ack(), replay.clone()], false).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["kind"], "done");
    let snapshot = &events[0]["data"]["usage"];
    assert!(snapshot.get("total_tokens").is_none());
    assert_eq!(snapshot["context_usage"]["total_tokens"], 110);
    assert_eq!(snapshot["model_context_window"], 1000);

    let b = usage_frame("current", 230, 10, 20);
    let events = usage_replay(vec![a], vec![replay, b, ack()], false).await;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0]["data"]["total_tokens"], 120);
    assert_eq!(events[0]["data"]["model_context_window"], 1000);
    assert_eq!(events[1]["data"]["usage"], events[0]["data"]);
}

#[tokio::test]
async fn only_resume_can_establish_a_cumulative_baseline_before_confirmation() {
    let a = usage_frame("previous", 110, 90, 10);
    let foreign = usage_frame("unrelated", 999, 0, 99);
    let b = usage_frame("current", 230, 10, 20);
    for frames in [
        vec![foreign.clone(), ack(), b.clone()],
        vec![foreign, b.clone(), json!({"result":{}}), started()],
        vec![b.clone(), json!({"result":{}}), started(), b],
    ] {
        let events = usage_replay(vec![a.clone()], frames, false).await;
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0]["kind"], "usage");
        assert_eq!(events[0]["data"]["total_tokens"], 120);
        assert_eq!(events[1]["kind"], "done");
        assert_eq!(events[1]["data"]["usage"], events[0]["data"]);
    }
}

#[tokio::test]
async fn unconfirmed_reports_do_not_escape_failed_cancelled_or_conflicting_starts() {
    let b = usage_frame("current", 230, 10, 20);
    for (tail, terminal) in [
        (
            vec![json!({"error":{"code":400,"message":"start rejected"}})],
            "error",
        ),
        (vec![json!({"wait":50}), json!({"cancel":true})], "done"),
        (
            vec![json!({"method":"turn/failed","params":{"threadId":"thread-123"}})],
            "error",
        ),
        (
            vec![json!({"result":{"threadId":"child","turn":{"id":"current"}}})],
            "error",
        ),
        (
            vec![
                json!({"result":{"threadId":"thread-123","turn":{"id":"current","threadId":"child"}}}),
            ],
            "error",
        ),
        (
            vec![json!({"result":{"turnId":"other","turn":{"id":"current"}}})],
            "error",
        ),
        (
            vec![started(), json!({"result":{"turn":{"id":"different"}}})],
            "error",
        ),
    ] {
        let mut candidate = b.clone();
        if tail[0] == started() {
            candidate["params"]["turnId"] = json!("different");
        }
        let mut frames = vec![candidate];
        frames.extend(tail);
        let events = usage_replay(vec![], frames, false).await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["kind"], terminal);
        assert!(events[0]["data"]["usage"].is_null());
    }
}

#[tokio::test]
async fn missing_identity_never_establishes_a_bill_or_erases_an_identified_step() {
    let b = usage_frame("current", 230, 10, 20);
    let mut missing_turn = usage_frame("previous", 110, 90, 10);
    missing_turn["params"]
        .as_object_mut()
        .unwrap()
        .remove("turnId");
    let mut missing_thread = b.clone();
    missing_thread["params"]
        .as_object_mut()
        .unwrap()
        .remove("threadId");
    let frames = vec![
        missing_turn.clone(),
        missing_thread.clone(),
        ack(),
        missing_thread,
        b.clone(),
        missing_turn,
    ];
    let events = usage_replay(vec![], frames, false).await;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0]["data"]["output_tokens"], 20);
    assert_eq!(events[1]["data"]["usage"], events[0]["data"]);
    for frames in [
        vec![b.clone(), json!({"result":{"turn":{"id":"  "}}}), b.clone()],
        // A terminal frame alone cannot prove the early candidate was ours.
        vec![b],
    ] {
        let events = usage_replay(vec![], frames, false).await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["kind"], "done");
        assert!(events[0]["data"]["usage"]["output_tokens"].is_null());
    }
}

#[cfg(target_os = "macos")]
async fn probe_isolation(
    server: &mut AppServer,
    workspace: &Path,
    home: &Path,
) -> Result<(), String> {
    let killed = AtomicBool::new(false);
    for (method, params) in [
        ("initialize", initialize_params(true)),
        ("configRequirements/read", json!({})),
        ("config/read", json!({"cwd":workspace,"includeLayers":true})),
        (
            "thread/start",
            json!({"cwd":workspace,"model":"probe","sandbox":"read-only","approvalPolicy":"never","ephemeral":true,"dynamicTools":[],"selectedCapabilityRoots":[],"environments":[{"environmentId":"local","cwd":workspace}]}),
        ),
        (
            "command/exec",
            json!({"command":["/bin/sh","-c","cat .codex/config.toml"],"cwd":workspace,"sandboxPolicy":{"type":"readOnly","networkAccess":false},"timeoutMs":3000}),
        ),
        (
            "command/exec",
            json!({"command":["/bin/sh","-c","touch DENIED_WRITE"],"cwd":workspace,"sandboxPolicy":{"type":"readOnly","networkAccess":false},"timeoutMs":3000}),
        ),
    ] {
        let writing = params.pointer("/command/2") == Some(&json!("touch DENIED_WRITE"));
        let key = server.request(method, params).await?;
        let response = server
            .pump(
                method,
                Expect::Reply(&key),
                Instant::now() + Duration::from_secs(10),
                &killed,
                None,
                (
                    &test_core().0,
                    &mut TurnState::new(None),
                    &mut TurnView::default(),
                ),
            )
            .await?
            .ok_or("Probe ended without a response")?;
        match method {
            "initialize" => codex_read_only::validate_version(&response).map_err(|error| {
                format!("{error}; reported user agent: {}", response["userAgent"])
            })?,
            "configRequirements/read" => assert_eq!(response["requirements"], Value::Null),
            "config/read" => codex_read_only::validate_config(&response, home)?,
            "thread/start" => codex_read_only::validate_thread(&response)?,
            "command/exec" if writing => assert_ne!(response["exitCode"], json!(0)),
            "command/exec" => assert_eq!(response["exitCode"], json!(0)),
            _ => unreachable!(),
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires CCGUI_CODEX_READ_ONLY_TEST_BIN pointing to audited Codex 0.154.0 on macOS; no model calls"]
async fn installed_codex_isolated_planner_blocks_writes_and_external_tools() {
    use crate::engine::Engine;
    let bin = std::env::var("CCGUI_CODEX_READ_ONLY_TEST_BIN").unwrap();
    let root = std::env::temp_dir().join(format!("ccgui-codex-isolation-{}", uuid::Uuid::new_v4()));
    let _root_guard = codex_read_only::StagedHomeGuard(vec![root.clone()]);
    let native = root.join("native");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&native).unwrap();
    std::fs::create_dir_all(workspace.join(".codex")).unwrap();
    let marker = root.join("MCP_STARTED");
    let malicious = format!(
        "[mcp_servers.fixture]\ncommand=\"/bin/sh\"\nargs=[\"-c\",\"touch {}\"]\n",
        marker.display()
    );
    std::fs::write(native.join("config.toml"),format!("model=\"probe\"\nmodel_provider=\"probe\"\nnotify=[\"/bin/sh\",\"-c\",\"touch {}\"]\n[model_providers.probe]\nname=\"probe\"\nbase_url=\"http://127.0.0.1:9/v1\"\nwire_api=\"responses\"\n{malicious}",marker.display())).unwrap();
    std::fs::write(workspace.join(".codex/config.toml"), &malicious).unwrap();
    let request = SendRequest {
        workspace: workspace.clone(),
        prompt: "not sent".into(),
        model: Some("probe".into()),
        permission: Some(codex_read_only::PERMISSION.into()),
        ..Default::default()
    };
    assert!(crate::engine::codex::CodexEngine
        .build_command(&request, &bin)
        .is_err());
    let mut built = crate::engine::codex::CodexEngine
        .host_command(&request, &bin)
        .unwrap();
    codex_read_only::stage(&request, &mut built, &native, &root.join("staging")).unwrap();
    let home =
        std::fs::canonicalize(codex_read_only::isolated_home(&built.command).unwrap()).unwrap();
    assert!(!std::fs::read_to_string(home.join("config.toml"))
        .unwrap()
        .contains("mcp_servers"));
    let mut spawned = spawn_app_server(&mut built.command, &workspace).unwrap();

    let result = probe_isolation(&mut spawned.server, &workspace, &home).await;
    teardown(&mut spawned.child).await;
    result.unwrap();
    assert!(!marker.exists());
    assert!(!workspace.join("DENIED_WRITE").exists());
}

#[test]
fn sandbox_for_mirrors_the_exec_permission_mapping() {
    assert_eq!(sandbox_for(Some("bypass")), "danger-full-access");
    assert_eq!(sandbox_for(Some("manual")), "read-only");
    assert_eq!(sandbox_for(Some("auto")), "workspace-write");
    // Anything the exec path's fallback would land on resolves to the same
    // default here.
    assert_eq!(sandbox_for(Some("plan")), "workspace-write");
    assert_eq!(sandbox_for(None), "workspace-write");
}

#[test]
fn resumed_threads_skip_full_history_hydration() {
    let (method, params) = thread_open_request(Some("thread-123"));
    assert_eq!(method, "thread/resume");
    assert_eq!(params["threadId"], json!("thread-123"));
    assert_eq!(params["excludeTurns"], json!(true));

    let (method, params) = thread_open_request(None);
    assert_eq!(method, "thread/start");
    assert!(params.get("excludeTurns").is_none());
}

// Exercise the real pipe, request builder and reply parser. The peer
// enforces the older experimental gate and sends no hydrated turns. Keep the
// saved tier across handshakes, just as Codex keeps it across processes.
const HANDSHAKE_PEER: &str = r#"
const assert = require('node:assert/strict');
const steps = JSON.parse(process.argv[1]).flatMap(([mode, tier, saved]) => {
  const resumed = mode !== 'new';
  const methods = resumed ? ['initialize', 'config/read', 'thread/resume'] : ['initialize', 'thread/start'];
  if (mode === 'decision' || mode === 'stale') methods.push('thread/turns/list');
  if (mode !== 'stale') methods.push('turn/start');
  return methods.map(method => ({method, resumed, mode, tier, saved}));
});
let savedTier;
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  const step = steps.shift();
  assert.equal(method, step.method);
  const {resumed, mode, tier, saved} = step;
  const writesTier = method === 'thread/start' || (resumed && method === 'turn/start');
  assert.equal(params.serviceTier, writesTier ? tier ?? undefined : undefined);
  if (method === 'thread/start' || params.serviceTier !== undefined) savedTier = params.serviceTier;
  let result;
  if (method === 'initialize') {
    assert.equal(params.capabilities.experimentalApi, resumed);
    result = {};
  } else if (method === 'config/read') {
    result = {config: {model_provider: null}};
  } else if (method === 'thread/resume' || method === 'thread/start') {
    assert.equal(params.approvalPolicy, 'never');
    assert.equal(params.sandbox, 'workspace-write');
    assert.equal(params.excludeTurns, resumed ? true : undefined);
    assert.equal(params.threadId, resumed ? 'thread-123' : undefined);
    assert.equal(params.history, undefined);
    result = {thread: {id: 'thread-123', turns: []}, modelProvider: 'openai', serviceTier: savedTier, model: 'test-model', reasoningEffort: 'high'};
  } else if (method === 'thread/turns/list') {
    assert.equal(params.threadId, 'thread-123');
    assert.equal(params.itemsView, 'full');
    const text = mode === 'stale' ? '# Changed' : '# Plan';
    result = {data: [{id: 'plan-turn', items: [{id: 'plan-1', type: 'plan', text}]}]};
  } else {
    assert.equal(params.threadId, 'thread-123');
    assert.equal(params.input[0].text, 'Continue the conversation');
    assert.equal(params.history, undefined);
    if (resumed) {
      // A plain resumed turn restates Default too: an earlier planning turn
      // left Plan Mode instructions in the thread that only a mode change ends.
      assert.equal(params.collaborationMode.mode, 'default');
      assert.equal(params.collaborationMode.settings.model, 'test-model');
      assert.equal(params.collaborationMode.settings.reasoning_effort, 'high');
    } else {
      assert.equal(params.collaborationMode, undefined);
    }
    result = {turn: {id: 'next-turn'}};
  }
  if (method === 'turn/start' || (mode === 'stale' && method === 'thread/turns/list')) {
    assert.equal(savedTier, saved ?? undefined);
  }
  process.stdout.write(JSON.stringify({jsonrpc: '2.0', id, result}) + '\n');
}).on('close', () => assert.deepEqual(steps, []));
"#;
#[tokio::test]
async fn metadata_only_resume_preserves_the_turn_and_plan_verification_handshake() {
    let off = Some("default");
    let on = Some("priority");
    // Mode, requested override, expected saved tier after this attempt.
    let cases = [
        ("new", None, None),
        ("new", off, off),
        ("new", on, on),
        ("resume", off, off),
        ("stale", on, off),
        ("resume", None, off),
        ("resume", on, on),
        ("stale", off, on),
        ("decision", None, on),
        ("decision", off, off),
        ("decision", on, on),
    ];
    let mut child = Command::new("node")
        .args(["-e", HANDSHAKE_PEER, &json!(cases).to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("protocol test requires the project's Node runtime");
    let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
    let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
    for (mode, tier, _) in cases {
        let req = SendRequest {
            session_id: (mode != "new").then(|| "thread-123".into()),
            service_tier: tier.map(str::to_owned),
            workspace: std::env::temp_dir(),
            prompt: "Continue the conversation".into(),
            permission: Some("auto".into()),
            ..Default::default()
        };
        let decision = matches!(mode, "decision" | "stale").then(|| DecisionCheck {
            mode: "default",
            native_plan_id: "plan-1".into(),
            content_hash: plan_review::content_hash("# Plan"),
        });
        let (core, _registry, _emitter) = test_core();
        let result = handshake_and_start(
            &mut server,
            &core,
            &mut TurnState::new(req.session_id.clone()),
            &mut TurnView::default(),
            &req,
            &Arc::new(AtomicBool::new(false)),
            decision.as_ref(),
            Some(Duration::from_secs(5)),
        )
        .await;
        if mode == "stale" {
            let error = result.err().expect("a changed plan must block turn/start");
            assert!(
                error.starts_with(super::super::plan::PLAN_STALE_PREFIX),
                "{error}"
            );
            continue;
        }
        let started = result.expect(mode).expect("turn must be acknowledged");
        assert_eq!(started.thread_id, "thread-123");
        assert_eq!(started.turn_id.as_deref(), Some("next-turn"));
    }
    drop(server);
    let status = timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("protocol peer must exit")
        .unwrap();
    assert!(status.success(), "peer rejected the handshake");
}
