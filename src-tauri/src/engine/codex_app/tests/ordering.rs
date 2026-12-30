use super::*;

/// A late frame can name this thread but belong to its previous turn.
/// Keep reading until the known live turn settles, including on compact.
#[tokio::test]
async fn a_late_completion_cannot_settle_the_next_turn_on_the_same_thread() {
    let peer = r#"
const send = value => process.stdout.write(JSON.stringify(value) + '\n');
const threadId = 'thread-123';
const done = id => send({method:'turn/completed',params:{threadId,turn:{id,status:'completed'}}});
const text = (turnId, text) => send({method:'item/completed',params:{
  threadId, turnId, item:{id:'message-' + turnId, type:'agentMessage', text}
}});
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  const {id, method} = JSON.parse(line);
  if (method === 'initialize') return send({id,result:{}});
  if (method === 'config/read') return send({id,result:{config:{model_provider:null}}});
  if (method === 'thread/resume') return send({id,result:{modelProvider:'openai',thread:{id:threadId}}});
  if (method === 'turn/start') {
    send({id,result:{turn:{id:'current'}}});
  } else if (method === 'thread/compact/start') {
    send({id,result:{}});
    send({method:'turn/started',params:{threadId,turn:{id:'current'}}});
  } else {
    throw new Error(method);
  }
  text('old', 'late');
  done('old');
  text('current', '本轮 🧪');
  done('current');
});
"#;
    for compact in [false, true] {
        let (core, _, emitter) = test_core();
        let mut req = compact_request();
        req.native_compact = compact;
        req.prompt = "test".into();
        let mut state = TurnState::new(req.session_id.clone());
        replay(peer, req, &core, &mut state).await.unwrap();
        let text: Vec<Value> = flushed(&core, &emitter)
            .into_iter()
            .filter(|(kind, _)| kind == "message")
            .map(|(_, data)| data["text"].clone())
            .collect();
        assert_eq!(text, [json!("本轮 🧪")], "compact={compact}");
    }
}

#[tokio::test]
async fn an_explicit_turn_failure_without_status_cannot_settle_as_done() {
    let (core, registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let entry = registry.get(&core.run_id).unwrap();
    let frame = json!({"method":"turn/failed","params":{"turn":{"id":"failed"}}});
    assert!(matches!(
        route(&core, &mut state, &mut view, &frame),
        Handled::Ended
    ));
    settle(
        &core,
        &mut state,
        &view,
        Ok(()),
        &entry.killed,
        entry.pid,
        None,
    )
    .await;
    assert_eq!(registry.active_run_count(), 0);
    let events = flushed(&core, &emitter);
    assert_eq!(
        events,
        [("error".into(), json!("codex reported a failed turn"))]
    );
}

async fn replay(
    peer: &str,
    req: SendRequest,
    core: &TurnCore,
    state: &mut TurnState,
) -> Result<(), String> {
    let mut command = Command::new("node");
    command.args(["-e", peer]);
    let mut spawned = spawn_app_server(&mut command, &req.workspace).unwrap();
    let result = timeout(
        Duration::from_secs(5),
        handshake_and_turn(
            &mut spawned.server,
            core,
            state,
            &mut TurnView::default(),
            &req,
            &Arc::new(AtomicBool::new(false)),
            None,
        ),
    )
    .await;
    teardown(&mut spawned.child).await;
    result.expect("protocol replay timed out")
}

/// The response pump can be waiting for the turn ack while unrelated
/// steer replies and the final event arrive. Only the ended run is drained.
#[tokio::test]
async fn a_fast_completion_preserves_pending_answer_ownership() {
    let peer = r#"
const send = v => process.stdout.write(JSON.stringify(v) + '\n');
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  const {id, method} = JSON.parse(line);
  if (method === 'initialize') return send({id,result:{}});
  if (method === 'config/read') return send({id,result:{config:{model_provider:null}}});
  if (method === 'thread/resume') return send({id,result:{modelProvider:'openai',thread:{id:'thread-123'}}});
  if (method !== 'turn/start') throw new Error(method);
  send({id:'answer-2',error:{code:400,message:'rejected answer'}});
  send({id:'answer-1',result:{turnId:'fast'}});
  send({method:'turn/completed',params:{threadId:'thread-123',turn:{id:'fast',status:'completed'}}});
  send({id,result:{turn:{id:'fast'}}});
});
"#;
    let (core, registry, emitter) = test_core();
    let entry = registry.get(&core.run_id).unwrap();
    let pending = |run: &str, id: &str| registry.register_pending_rpc_reply(run, id).unwrap();
    let accepted = pending(&core.run_id, "answer-1");
    let rejected = pending(&core.run_id, "answer-2");
    let unanswered = pending(&core.run_id, "answer-3");
    let other = pending("concurrent", "answer-1");
    let mut req = compact_request();
    req.native_compact = false;
    let mut state = TurnState::new(req.session_id.clone());
    replay(peer, req, &core, &mut state).await.unwrap();
    settle(
        &core,
        &mut state,
        &TurnView::default(),
        Ok(()),
        &entry.killed,
        entry.pid,
        None,
    )
    .await;
    assert!(registry.resolve_pending_rpc_reply("concurrent", "answer-1", Ok(json!("other"))));
    assert_eq!(other.await.unwrap().unwrap(), json!("other"));
    assert_eq!(accepted.await.unwrap().unwrap(), json!({"turnId":"fast"}));
    assert!(rejected
        .await
        .unwrap()
        .unwrap_err()
        .contains("rejected answer"));
    assert!(unanswered
        .await
        .unwrap()
        .unwrap_err()
        .contains("before the answer was acknowledged"));
    assert_eq!(registry.active_run_count(), 0);
    let terminal = flushed(&core, &emitter)
        .into_iter()
        .map(|(kind, _)| kind)
        .filter(|kind| matches!(kind.as_str(), "error" | "done"))
        .collect::<Vec<_>>();
    assert_eq!(terminal, ["done"]);
}

#[tokio::test]
async fn managed_requirements_abort_read_only_preflight_before_thread_start() {
    let peer = r#"
const send = v => process.stdout.write(JSON.stringify(v) + '\n');
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  if (method === 'initialize' && params.capabilities.experimentalApi) {
    return send({id, result:{userAgent:'codex/0.154.0'}});
  }
  if (method === 'configRequirements/read') return send({id,result:{requirements:{}}});
  throw new Error(method);
});
"#;
    let mut req = compact_request();
    req.session_id = None;
    req.native_compact = false;
    req.permission = Some(codex_read_only::PERMISSION.into());
    let (core, _, emitter) = test_core();
    let result = replay(peer, req, &core, &mut TurnState::new(None)).await;
    assert_eq!(
        result.unwrap_err(),
        "Codex read-only planning does not support managed requirements"
    );
    assert!(flushed(&core, &emitter).is_empty());
}

/// Abort the IPC future after the peer was spawned but before the detached
/// reader exists. The run and its alias must not occupy a slot forever.
#[tokio::test]
async fn aborted_plan_handshake_releases_both_registry_keys() {
    let (core, registry, _) = test_core();
    let entry = registry.get(&core.run_id).unwrap();
    registry.insert("thread-123".into(), entry.clone());
    let mut req = compact_request();
    req.native_compact = false;
    req.prompt = "approve".into();
    let mut command = Command::new("node");
    command.args(["-e", "process.stdin.resume()"]);
    let built = BuiltCommand {
        command,
        stdin_payload: None,
        keep_stdin_open: true,
        cleanup_files: vec![],
        mcp_restore: None,
        preassigned_session_id: None,
    };
    let check = DecisionCheck {
        mode: "default",
        native_plan_id: "plan-1".into(),
        content_hash: plan_review::content_hash("# Plan"),
    };
    let startup = tokio::spawn(async move {
        let mut state = TurnState::new(req.session_id.clone());
        let mut view = TurnView::default();
        let run = super::super::decision::DecisionRun::new(core, &entry);
        let _ = run.start(&mut state, &mut view, &req, built, &check).await;
    });
    timeout(Duration::from_secs(5), async {
        while registry.get("test-run").unwrap().stdin.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the app-server writer was never registered");
    startup.abort();
    assert!(startup.await.unwrap_err().is_cancelled());
    assert!(registry.get("test-run").is_none());
    assert!(registry.get("thread-123").is_none());
    assert_eq!(registry.active_run_count(), 0);
}

/// Start several different tools and finish them in reverse order. A row
/// keeps its own projected arguments, output shape, error flag and id.
#[tokio::test]
async fn interleaved_tools_keep_their_own_receipt_and_error_shape() {
    let (core, _, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let cases = [
        (
            "mcpToolCall",
            json!({"server":"example", "tool":"check", "arguments":{"id":1}}),
            json!({"error":{"message":"failed"},"status":"failed"}),
            json!({"error":{"message":"failed"},"status":"failed","isError":true}),
        ),
        (
            "dynamicToolCall",
            json!({"namespace":"a", "tool":"check", "arguments":{"id":2}}),
            json!({"success":false,"contentItems":[]}),
            json!({"success":false,"contentItems":[],"isError":true}),
        ),
        (
            "imageGeneration",
            json!({"revisedPrompt":"生成 🧪"}),
            json!({"status":"completed","savedPath":"output.png"}),
            json!({"status":"completed","savedPath":"output.png"}),
        ),
        (
            "webSearch",
            json!({"query":"example", "action":"search"}),
            json!({"results":[],"status":"completed"}),
            json!({"results":[]}),
        ),
    ];
    let project = |kind: &str, fields: &Value, method: &str| {
        let mut item = fields.clone();
        item["type"] = json!(kind);
        item["id"] = json!(kind);
        json!({"method":method, "params":{"item":item}})
    };
    for (kind, args, _, _) in &cases {
        let event = project(kind, args, "item/started");
        route(&core, &mut state, &mut view, &event);
    }
    for (kind, args, receipt, _) in cases.iter().rev() {
        let mut event = project(kind, receipt, "item/completed");
        event["params"]["item"]["tool"] = args["tool"].clone();
        route(&core, &mut state, &mut view, &event);
    }
    let rows: Vec<Value> = flushed(&core, &emitter)
        .into_iter()
        .filter(|(kind, _)| kind == "message")
        .map(|(_, row)| row)
        .collect();
    assert_eq!(rows.len(), cases.len() * 2);
    for (i, (kind, args, _, result)) in cases.iter().enumerate() {
        let start = &rows[i];
        let finish = &rows[rows.len() - i - 1];
        assert_eq!(start["toolCallId"], *kind);
        assert_eq!(finish["toolCallId"], *kind);
        assert_eq!(finish["text"], start["text"]);
        assert_eq!(&start["args"], args);
        assert_eq!(&finish["result"], result);
    }
}

/// A request differs from a notification. Even a stale request needs a
/// reply, or the caller will wait for a card we cannot show in this turn.
#[tokio::test]
async fn a_stale_user_input_request_cannot_park_in_the_active_turn() {
    let (core, registry, emitter) = test_core();
    let mut view = TurnView {
        thread_id: Some("thread-123".into()),
        turn_id: Some("current".into()),
        ..TurnView::default()
    };
    let request = json!({
        "id": 42,
        "method": "item/tool/requestUserInput",
        "params": {
            "threadId": "thread-123",
            "turnId": "old",
            "questions": [{
                "id": "q1",
                "question": "Which one?",
                "options": [{ "label": "Alpha" }],
            }],
        },
    });
    let mut state = TurnState::new(view.thread_id.clone());
    let Handled::Answer(response) = route(&core, &mut state, &mut view, &request) else {
        panic!("the stale request must receive an empty reply");
    };
    assert_eq!(response["id"], json!(42));
    assert_eq!(response["result"], json!({"answers":{}}));
    assert!(registry.take_questions("test-run").is_empty());
    assert!(flushed(&core, &emitter).is_empty());
}

#[tokio::test]
async fn a_turn_started_before_its_ack_rejects_the_previous_completion() {
    let peer = r#"
const send = v => process.stdout.write(JSON.stringify(v) + '\n');
const threadId = 'thread-123';
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  const {id, method} = JSON.parse(line);
  if (method === 'initialize') return send({id,result:{}});
  if (method === 'config/read') return send({id,result:{config:{model_provider:null}}});
  if (method === 'thread/resume') return send({id,result:{modelProvider:'openai',thread:{id:threadId}}});
  if (method !== 'turn/start') throw new Error(method);
  send({method:'turn/started',params:{threadId,turn:{id:'current'}}});
  send({method:'turn/completed',params:{threadId,turn:{id:'old',status:'failed'}}});
  send({method:'turn/completed',params:{threadId,turn:{id:'current',status:'completed'}}});
  send({id,result:{turn:{id:'current'}}});
});
"#;
    let (core, _, emitter) = test_core();
    let mut req = compact_request();
    req.native_compact = false;
    let mut state = TurnState::new(req.session_id.clone());
    replay(peer, req, &core, &mut state).await.unwrap();
    assert!(!state.saw_error, "{:?}", flushed(&core, &emitter));
}
