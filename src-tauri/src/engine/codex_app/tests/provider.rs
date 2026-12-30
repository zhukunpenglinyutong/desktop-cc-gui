use super::*;

// Codex 0.180 may resume on the *original* provider even when a different
// one was selected for this process. Assert the exact wire boundary: no
// prompt, compaction or plan review may reach such a thread.
const PEER: &str = r#"
const assert = require('node:assert/strict');
const mode = process.argv[1];
const methods = ['initialize'];
if (mode !== 'fresh') methods.push('config/read');
if (!['config-error', 'missing-field', 'empty-field', 'invalid-field'].includes(mode)) {
  methods.push(mode === 'fresh' ? 'thread/start' : 'thread/resume');
}
if (['fresh', 'same', 'legacy', 'implicit-same'].includes(mode)) methods.push('turn/start');
const send = frame => process.stdout.write(JSON.stringify(frame) + '\n');
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  assert.equal(method, methods.shift());
  if (method === 'initialize') return send({id,result:{}});
  if (method === 'config/read') {
    assert.deepEqual(params, {cwd:'test-workspace',includeLayers:false,excludeOrigins:true});
    if (mode === 'legacy') return send({id,error:{code:-32601,message:'unsupported'}});
    if (mode === 'config-error') return send({id,error:{code:-32603,message:'config-secret'}});
    const config = {model_provider: mode === 'official' ? null : 'relay', token:'config-secret'};
    if (mode === 'missing-field') delete config.model_provider;
    if (mode === 'empty-field') config.model_provider = ' ';
    if (mode === 'invalid-field') config.model_provider = {id: 'unexpected'};
    return send({id,result:{config}});
  }
  if (method === 'turn/start') return send({id,result:{turn:{id:'t1'}}});
  assert.equal(params.modelProvider, undefined);
  if (mode === 'other') return send({id,error:{code:-32600,message:'policy conflict',
    data:{type:'modelProviderRequired',modelProvider:'custom'}}});
  if (['missing', 'same-missing', 'no-channel'].includes(mode)) {
    return send({id,error:{code:-32600,message:'upstream-secret',
      data:{type:'modelProviderNotConfigured',modelProvider:mode === 'same-missing' ? 'relay' : 'custom'}}});
  }
  const thread = {id:'thread-123'};
  if (mode === 'nested' || mode === 'contradictory') thread.modelProvider = 'custom';
  const result = {thread};
  if (!['nested', 'unreported'].includes(mode)) {
    result.modelProvider = ['same', 'contradictory', 'implicit-same'].includes(mode) ? 'relay' : 'custom';
  }
  send({id,result});
}).on('close', () => assert.deepEqual(methods, []));
"#;

async fn replay(mode: &str) -> Result<(), String> {
    let mut child = Command::new("node")
        .args(["-e", PEER, mode])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
    let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
    let req = SendRequest {
        session_id: (mode != "fresh").then(|| "thread-123".into()),
        provider_id: (!mode.starts_with("implicit-") && mode != "no-channel")
            .then(|| crate::config::LOCAL_PROVIDER_ID.into()),
        workspace: "test-workspace".into(),
        native_compact: mode == "nested",
        prompt: "unsent".into(),
        ..Default::default()
    };
    let decision = (mode == "decision").then(|| DecisionCheck {
        mode: "default",
        native_plan_id: "plan".into(),
        content_hash: plan_review::content_hash("plan"),
    });
    let (core, _, emitter) = test_core();
    let result = timeout(
        Duration::from_secs(5),
        handshake_and_start(
            &mut server,
            &core,
            &mut TurnState::new(req.session_id.clone()),
            &mut TurnView::default(),
            &req,
            &Arc::new(AtomicBool::new(false)),
            decision.as_ref(),
            None,
        ),
    )
    .await
    .expect(mode);
    drop(server);
    let status = timeout(Duration::from_secs(5), child.wait())
        .await
        .expect(mode)
        .unwrap();
    assert!(status.success(), "{mode}: invalid RPC sequence");
    if result.is_err() {
        assert!(flushed(&core, &emitter).is_empty(), "{mode}");
    }
    result
        .map(|started| assert!(started.is_some()))
        .map_err(|error| terminal_message(error, &Mutex::new("stderr-secret".into())))
}

#[tokio::test]
async fn mismatched_provider_blocks_the_turn_before_any_input_is_sent() {
    for mode in ["missing", "silent", "nested", "decision", "official"] {
        let error = replay(mode).await.unwrap_err();
        let json = error
            .strip_prefix("CCGUI_CODEX_PROVIDER_CONFLICT:")
            .expect(mode);
        assert_eq!(
            serde_json::from_str::<Value>(json).unwrap(),
            json!({
                "providerId": crate::config::LOCAL_PROVIDER_ID,
                "requiredProvider": "custom",
                "modelProvider": if mode == "official" { "openai" } else { "relay" },
            }),
            "{mode}"
        );
    }
}

#[tokio::test]
async fn provider_check_never_invents_a_migration_target() {
    for mode in ["fresh", "same", "legacy"] {
        replay(mode).await.expect(mode);
    }
    for (mode, id) in [("same-missing", "relay"), ("no-channel", "custom")] {
        assert_eq!(
            replay(mode).await.unwrap_err(),
            format!("CCGUI_CODEX_PROVIDER_MISSING:{id}")
        );
    }
    assert_eq!(replay("other").await.unwrap_err(), "policy conflict");
    for mode in [
        "config-error",
        "missing-field",
        "empty-field",
        "invalid-field",
        "contradictory",
        "unreported",
    ] {
        assert_eq!(
            replay(mode).await.unwrap_err(),
            "CCGUI_CODEX_PROVIDER_CHECK_FAILED"
        );
    }
}

#[tokio::test]
async fn implicit_channel_checks_the_actual_provider_before_submitting_input() {
    // Plugins may omit providerId. Never suggest a branch on an unknown GUI
    // channel, or submit the prompt if the CLI pinned the original provider.
    replay("implicit-same").await.unwrap();
    assert_eq!(
        replay("implicit-mismatch").await.unwrap_err(),
        "CCGUI_CODEX_PROVIDER_CHECK_FAILED"
    );
}
