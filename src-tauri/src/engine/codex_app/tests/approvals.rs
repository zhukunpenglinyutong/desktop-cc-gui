use super::*;

// No model or credentials: the peer speaks the app-server protocol over the
// same pipes as Codex, including approvals interleaved with the turn/start ack.
const PEER: &str = r#"
const assert = require('node:assert/strict');
const mode = process.argv[1];
const send = value => process.stdout.write(JSON.stringify(value) + '\n');
const threadId = 'thread-123', turnId = 'this-turn';
const command = 'echo check';
const base = {threadId, turnId, itemId:'shell-1', command, cwd:process.cwd(), reason:'test'};
const ask = (id, params=base, method='item/commandExecution/requestApproval') => send({id, method, params});
const results = {};
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
    const {id, method, params, result} = JSON.parse(line);
    if (method === 'initialize') {
        assert.equal(params.capabilities.experimentalApi, true);
        send({id, result:{}});
    } else if (method === 'config/read') {
        assert.equal(mode, 'resume');
        send({id, result:{config:{model_provider:null}}});
    } else if (method === 'thread/start' || method === 'thread/resume') {
        assert.equal(method, mode === 'resume' ? 'thread/resume' : 'thread/start');
        assert.equal(params.sandbox, 'read-only');
        assert.equal(params.approvalPolicy, 'on-request');
        assert.equal(params.approvalsReviewer, 'user');
        send({id, result:{thread:{id:threadId}, modelProvider:'openai', model:'test', sandbox:{type:'readOnly'},
            approvalPolicy:'on-request', approvalsReviewer:mode === 'mismatch' ? 'auto_review' : 'user'}});
    } else if (method === 'turn/start') {
        assert.notEqual(mode, 'mismatch');
        send({method:'turn/started',params:{threadId,turn:{id:turnId}}});
        ask(7);
        send({id, result:{turn:{id:turnId}}});
        if (mode === 'interrupt') return;
        ask(7);
        ask('foreign', {...base,threadId:'child'});
        ask('old', {...base,turnId:'old'});
        ask('cancelled', {...base,itemId:'cancelled'});
        send({method:'serverRequest/resolved',params:{threadId,requestId:'cancelled'}});
        send({method:'item/started',params:{threadId,turnId,item:{
            type:'fileChange', id:'patch', changes:[{path:'a.txt',kind:{type:'add'},diff:'+new'}]
        }}});
        ask('file', {threadId,turnId,itemId:'patch'}, 'item/fileChange/requestApproval');
        ask('net', {threadId,turnId,itemId:'permission',cwd:process.cwd(),permissions:{network:{enabled:true}}}, 'item/permissions/requestApproval');
    } else if (method === 'turn/interrupt') {
        assert.equal(mode, 'interrupt');
        send({method:'turn/completed',params:{threadId,turn:{id:turnId,status:'interrupted'}}});
    } else {
        assert.equal(method, undefined);
        assert.equal(results[id], undefined);
        assert.notEqual(id, 'cancelled');
        results[id] = result;
        if (Object.keys(results).length === 5) {
            assert.deepEqual(results,{7:{decision:'accept'},foreign:{decision:'decline'},
                old:{decision:'decline'},file:{decision:'decline'},
                net:{permissions:{network:{enabled:true}},scope:'turn'}});
            send({method:'turn/completed',params:{threadId,turn:{id:turnId,status:'completed'}}});
        }
    }
});
"#;

async fn manual_run(mode: &str) {
    let (core, registry, emitter) = test_core();
    let entry = registry.get("test-run").unwrap();
    let sink = core.sink.clone();
    let mut req = compact_request();
    req.native_compact = false;
    req.permission = Some("manual".into());
    req.session_id = (mode == "resume").then(|| "thread-123".into());
    req.prompt = "test".into();
    let mut command = Command::new("node");
    command.args(["-e", PEER, mode]);
    let built = BuiltCommand {
        command,
        stdin_payload: None,
        keep_stdin_open: true,
        cleanup_files: Vec::new(),
        mcp_restore: None,
        preassigned_session_id: None,
    };
    let task = tokio::spawn(run_app_server_turn(
        core,
        crate::engine::ChatInput::Desktop,
        req,
        built,
        entry.killed.clone(),
        entry.pid,
    ));
    let events = || {
        sink.flush();
        emitter
            .0
            .lock()
            .unwrap()
            .iter()
            .flat_map(|raw| serde_json::from_str::<Vec<Value>>(raw).unwrap())
            .collect::<Vec<_>>()
    };
    let count = match mode {
        "mismatch" => 0,
        "interrupt" => 1,
        _ => 4,
    };
    let cards = loop {
        let cards: Vec<_> = events()
            .into_iter()
            .filter(|event| event["kind"] == "question")
            .collect();
        if cards.len() >= count || task.is_finished() {
            break cards;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(cards.len(), count, "{mode}: {:?}", events());
    let id = |index: usize| {
        cards[index]["data"]["requestId"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    if mode == "interrupt" {
        assert!(registry.kill("test-run"));
    } else if count > 0 {
        assert_eq!(
            cards[0]["data"]["permission"]["input"]["command"],
            "echo check"
        );
        assert_eq!(
            cards[2]["data"]["permission"]["input"]["changes"][0]["path"],
            "a.txt"
        );
        let yes = json!({"decision":"allow"});
        assert!(registry
            .answer_tool_permission(
                "test-run",
                id(0),
                Some(&json!({"decision":"allow","extra":true}))
            )
            .await
            .is_err());
        assert!(registry
            .answer_tool_permission("test-run", id(1), Some(&yes))
            .await
            .is_err());
        let (first, duplicate) = tokio::join!(
            registry.answer_tool_permission("test-run", id(0), Some(&yes)),
            registry.answer_tool_permission("test-run", id(0), Some(&yes))
        );
        assert_ne!(first.is_ok(), duplicate.is_ok());
        registry
            .answer_tool_permission("test-run", id(3), Some(&yes))
            .await
            .unwrap();
        registry
            .answer_tool_permission("test-run", id(2), None)
            .await
            .unwrap();
    }
    task.await.unwrap();
    let all = events();
    let last = all.last().unwrap();
    if mode == "mismatch" {
        assert_eq!(last["kind"], "error");
        assert!(last["data"].to_string().contains("on-request"), "{last}");
    } else {
        assert_eq!(last["kind"], "done", "{all:?}");
    }
    let settled: Vec<_> = all
        .iter()
        .filter(|e| e["kind"] == "question_settled")
        .collect();
    assert_eq!(settled.len(), count);
    if count == 4 {
        assert_eq!(settled[0]["data"]["requestId"], id(1));
        assert!(settled[0]["data"]["decision"].is_null());
        assert_eq!(settled[1]["data"]["decision"], "allow");
        assert_eq!(settled[3]["data"]["decision"], "deny");
    }
    assert!(entry.questions.lock().unwrap().is_empty());
    assert!(registry.5.lock().unwrap().is_empty());
}

#[tokio::test]
async fn manual_approvals_round_trip_on_start_resume_and_stop() {
    for mode in ["new", "resume", "interrupt", "mismatch"] {
        timeout(Duration::from_secs(8), manual_run(mode))
            .await
            .expect(mode);
    }
}

#[tokio::test(start_paused = true)]
async fn permission_timeout_and_changed_patch_expire_before_pending_clicks() {
    use crate::engine::codex_app::approvals::{Action, Approvals};
    let (core, registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut approvals = Approvals::open(&core).unwrap();
    let patch = json!({"itemId":"file","changes":[{"path":"a","diff":"+first"}]});
    approvals.observe(&core, &mut state, "item/fileChange/patchUpdated", &patch);
    let method = "item/fileChange/requestApproval";
    let params = json!({"itemId":"file"});
    assert!(matches!(
        approvals.request(&core, &mut state, method, &json!(0), &params),
        Some(Handled::Parked)
    ));
    let first = flushed(&core, &emitter)[0].1["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let started = Instant::now();
    assert!(
        matches!(approvals.expiration(&state).await, Some(Action::Expire(key)) if key == first)
    );
    assert_eq!(started.elapsed(), Duration::from_secs(300));
    core.settle_tool_permission(&mut state, &first, None);
    drop(approvals);

    let mut approvals = Approvals::open(&core).unwrap();
    approvals.observe(&core, &mut state, "item/fileChange/patchUpdated", &patch);
    assert!(matches!(
        approvals.request(&core, &mut state, method, &json!(1), &params),
        Some(Handled::Parked)
    ));
    let second = flushed(&core, &emitter).last().unwrap().1["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(first, second);
    let key = second.clone();
    let click = tokio::spawn(async move {
        registry
            .answer_tool_permission("test-run", key, Some(&json!({"decision":"allow"})))
            .await
    });
    tokio::task::yield_now().await;
    approvals.observe(
        &core,
        &mut state,
        "item/fileChange/patchUpdated",
        &json!({"itemId":"file","changes":[{"path":"a","diff":"+second"}]}),
    );
    approvals.observe(&core, &mut state, "item/fileChange/patchUpdated", &patch);
    let updated = Instant::now();
    assert!(
        matches!(approvals.expiration(&state).await, Some(Action::Expire(key)) if key == second)
    );
    assert_eq!(updated.elapsed(), Duration::ZERO);
    drop(approvals);
    assert!(click.await.unwrap().is_err());
}

#[tokio::test]
async fn conflicting_rpc_reuse_can_never_approve_the_replacement() {
    use crate::engine::codex_app::approvals::{Action, Approvals};
    let (core, _, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut approvals = Approvals::open(&core).unwrap();
    let method = "item/commandExecution/requestApproval";
    for command in ["echo first", "echo replacement"] {
        let params = json!({"itemId":"shell","command":command});
        approvals.request(&core, &mut state, method, &json!(1), &params);
    }
    let events = flushed(&core, &emitter);
    assert_eq!(events.len(), 1);
    let action = timeout(Duration::from_millis(100), approvals.expiration(&state))
        .await
        .unwrap();
    assert!(matches!(action, Some(Action::Expire(key)) if events[0].1["requestId"] == key));
}
