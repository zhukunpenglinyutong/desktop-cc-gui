use super::super::handshake::{sandbox_for, thread_open_request};
use super::*;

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
        session_id: None,
        workspace: workspace.clone(),
        prompt: "not sent".into(),
        prompt_contributions: Vec::new(),
        native_compact: false,
        images: vec![],
        model: Some("probe".into()),
        effort: None,
        service_tier: None,
        permission: Some(codex_read_only::PERMISSION.into()),
        additional_dirs: vec![],
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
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
// enforces the older experimental gate and sends no hydrated turns.
const HANDSHAKE_PEER: &str = r#"
const assert = require('node:assert/strict');
const mode = process.argv[1];
const resumed = mode !== 'new';
const methods = ['initialize', resumed ? 'thread/resume' : 'thread/start'];
if (mode === 'decision') methods.push('thread/turns/list');
methods.push('turn/start');
let step = 0;
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  assert.equal(method, methods[step++]);
  let result;
  if (method === 'initialize') {
    assert.equal(params.capabilities.experimentalApi, resumed);
    result = {};
  } else if (method === 'thread/resume' || method === 'thread/start') {
    assert.equal(params.approvalPolicy, 'never');
    assert.equal(params.sandbox, 'workspace-write');
    assert.equal(params.excludeTurns, resumed ? true : undefined);
    assert.equal(params.threadId, resumed ? 'thread-123' : undefined);
    assert.equal(params.history, undefined);
    result = {thread: {id: 'thread-123', turns: []}, model: 'test-model', reasoningEffort: 'high'};
  } else if (method === 'thread/turns/list') {
    assert.equal(params.threadId, 'thread-123');
    assert.equal(params.itemsView, 'full');
    result = {data: [{id: 'plan-turn', items: [{id: 'plan-1', type: 'plan', text: '# Plan'}]}]};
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
  process.stdout.write(JSON.stringify({jsonrpc: '2.0', id, result}) + '\n', () => {
    if (method === 'turn/start') process.exit(0);
  });
});
"#;
#[tokio::test]
async fn metadata_only_resume_preserves_the_turn_and_plan_verification_handshake() {
    for mode in ["new", "resume", "decision"] {
        let mut child = Command::new("node")
            .args(["-e", HANDSHAKE_PEER, mode])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("protocol test requires the project's Node runtime");
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
        let req = SendRequest {
            session_id: (mode != "new").then(|| "thread-123".into()),
            workspace: std::env::temp_dir(),
            prompt: "Continue the conversation".into(),
            prompt_contributions: Vec::new(),
            native_compact: false,
            images: Vec::new(),
            model: None,
            effort: None,
            service_tier: None,
            permission: Some("auto".into()),
            additional_dirs: Vec::new(),
            provider_id: None,
            computer_use: None,
            memory_bot: None,
            allowed_tools: None,
            no_tools: false,
            workspace_extensions: false,
        };
        let decision = (mode == "decision").then(|| DecisionCheck {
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
        let status = timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("protocol peer must exit")
            .unwrap();
        assert!(status.success(), "{mode}: peer rejected the handshake");
        let started = result.expect(mode).expect("turn must be acknowledged");
        assert_eq!(started.thread_id, "thread-123");
        assert_eq!(started.turn_id.as_deref(), Some("next-turn"));
    }
}
