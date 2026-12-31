use super::*;
use crate::engine::{registry::ChildEntry, ProcessRegistry};
use crate::event_sink::EventSink;
use std::sync::Mutex as StdMutex;
mod mock_server;
mod submission;
use mock_server::*;

use opencode_server::managed_stub::{stats, Binary};

struct ManagedTurn {
    state: Arc<OpencodeServerState>,
    handle: ServerHandle,
    registry: Arc<ProcessRegistry>,
    emitter: Arc<CollectingEmitter>,
    turn: tokio::task::JoinHandle<()>,
    bin: Binary,
}

impl ManagedTurn {
    async fn start(api: ApiFlavor, options: Value) -> Self {
        let bin = Binary::new("1.0", api);
        let state = Arc::new(OpencodeServerState::default());
        let handle = opencode_server::ensure_server(&state, &bin.path, 0)
            .await
            .unwrap();
        handle.post("/test", "", Some(options)).await.unwrap();
        let (core, mut req, emitter) = fixture("managed");
        req.session_id = Some("ses_mock1".into());
        let registry = core.registry.clone();
        let entry = registry.get("managed").unwrap();
        let turn = tokio::spawn(run_server_turn_with_probe_port(
            core,
            req,
            bin.path.clone(),
            state.clone(),
            state.try_begin_turn().unwrap(),
            entry.killed,
            entry.pid,
            0,
        ));
        let running = Self {
            state,
            handle,
            registry,
            emitter,
            turn,
            bin,
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while stats(&running.handle).await["prompts"] == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("managed stub never received the prompt");
        running
    }

    async fn finish(&mut self) {
        tokio::time::timeout(Duration::from_secs(6), &mut self.turn)
            .await
            .unwrap()
            .unwrap();
        assert!(self.registry.get("managed").is_none());
        assert!(self.registry.get("ses_mock1").is_none());
    }

    async fn assert_blocked(&self) {
        let selected = self.bin.selected();
        assert_eq!(
            self.state.update_requires_stop(selected),
            Err("OPENCODE_BUSY".into())
        );
        assert_eq!(
            self.state
                .with_idle_update(selected, true, async {
                    panic!("polled update while remote work is unsettled")
                })
                .await,
            Err::<(), _>("OPENCODE_BUSY".into())
        );
        assert_eq!(stats(&self.handle).await["busy"], true);
    }

    async fn wait_for_check(&self, after: u64) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while stats(&self.handle).await["checks"].as_u64().unwrap() <= after {
                // The previous pass may still be completing when we retry.
                assert_eq!(
                    self.state.update_requires_stop(self.bin.selected()),
                    Err("OPENCODE_BUSY".into())
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("missing status check");
    }

    async fn recover(&self) {
        self.handle
            .post("/test", "", Some(json!({"busy":false,"fail":false})))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match self.state.update_requires_stop(self.bin.selected()) {
                    Ok(true) => break,
                    Err(error) if error == "OPENCODE_BUSY" => {
                        tokio::time::sleep(Duration::from_millis(20)).await
                    }
                    result => panic!("unexpected update gate: {result:?}"),
                }
            }
        })
        .await
        .expect("an idle session must become updatable on retry");
        assert_eq!(
            self.state
                .with_idle_update(self.bin.selected(), true, async { Ok(7) })
                .await,
            Ok(7)
        );
    }
}

#[tokio::test]
async fn sse_eof_after_204_blocks_update_until_idle() {
    let mut run = ManagedTurn::start(ApiFlavor::V1, json!({"mode":"eof","fail":true})).await;
    run.finish().await;
    assert!(events(&run.emitter).iter().any(|(k, _)| k == "error"));
    run.assert_blocked().await;
    run.wait_for_check(0).await;
    run.handle
        .post("/test", "", Some(json!({"fail":false})))
        .await
        .unwrap();
    run.assert_blocked().await;
    run.wait_for_check(1).await;
    run.assert_blocked().await;
    assert_eq!(stats(&run.handle).await["aborts"], 0);
    run.recover().await;
}

#[tokio::test]
async fn late_idle_cannot_unlock_successor() {
    let mut run = ManagedTurn::start(ApiFlavor::V1, json!({"mode":"eof","delay":true})).await;
    run.finish().await;
    run.assert_blocked().await;
    run.wait_for_check(0).await;

    // A new run on the same session is accepted while the old idle snapshot is in flight.
    let (core, mut req, _) = fixture("next");
    req.session_id = Some("ses_mock1".into());
    let entry = core.registry.get("next").unwrap();
    run_server_turn_with_probe_port(
        core,
        req,
        run.bin.path.clone(),
        run.state.clone(),
        run.state.try_begin_turn().unwrap(),
        entry.killed,
        entry.pid,
        0,
    )
    .await;
    assert_eq!(stats(&run.handle).await["prompts"], 2);
    run.handle
        .post("/test", "", Some(json!({"delay":false})))
        .await
        .unwrap();
    run.assert_blocked().await;
    run.wait_for_check(1).await;
    run.assert_blocked().await;
    assert_eq!(stats(&run.handle).await["aborts"], 0);
    run.recover().await;
}

struct CollectingEmitter(StdMutex<Vec<String>>);
impl crate::event_sink::Emit for CollectingEmitter {
    fn emit_json(&self, _name: &str, raw_json: &str) {
        self.0.lock().unwrap().push(raw_json.to_string());
    }
}

fn asked() -> Value {
    json!({
        "id": "que_1",
        "sessionID": "ses_1",
        "questions": [
            { "question": "部署到哪?", "header": "目标",
              "options": [{ "label": "staging", "description": "预发" }, { "label": "prod" }] },
            { "question": "附带哪些组件?", "header": "组件", "multiple": true,
              "options": [{ "label": "api" }, { "label": "web" }, { "label": "worker" }] },
            { "question": "备注?", "header": "自由", "options": [] },
        ],
    })
}

#[test]
fn render_questions_maps_multiple_to_multiselect() {
    let rendered = render_questions(&asked());
    assert_eq!(rendered.len(), 3);
    assert_eq!(rendered[0]["header"], "目标");
    assert_eq!(rendered[0]["multiSelect"], false);
    assert_eq!(rendered[0]["options"][0]["description"], "预发");
    assert_eq!(rendered[1]["multiSelect"], true);
    assert_eq!(rendered[2]["options"], json!([]));
    // 缺 header 时兜底。
    assert_eq!(
        render_questions(&json!({ "questions": [{ "question": "x" }] }))[0]["header"],
        "提问"
    );
    assert_eq!(render_questions(&json!({})), Vec::<Value>::new());
}

#[test]
fn reply_answers_orders_labels_and_free_text_per_question() {
    let answers = json!({
        "部署到哪?": "prod",
        "附带哪些组件?": ["api", "worker"],
        "备注?": "周三灰度",
    });
    let reply = reply_answers(&asked(), &answers).expect("reply");
    assert_eq!(
        reply,
        vec![
            vec!["prod".to_string()],
            vec!["api".to_string(), "worker".to_string()],
            vec!["周三灰度".to_string()],
        ]
    );
    // 未回答的问题回空数组,位置不动。
    let partial = reply_answers(&asked(), &json!({})).expect("reply");
    assert_eq!(partial, vec![Vec::<String>::new(), Vec::new(), Vec::new()]);
    // 畸形上下文不悄悄吞掉。
    assert!(reply_answers(&json!({}), &answers).is_none());
}

fn fixture(run_id: &str) -> (TurnCore, SendRequest, Arc<CollectingEmitter>) {
    let emitter = Arc::new(CollectingEmitter(StdMutex::new(Vec::new())));
    let registry = Arc::new(ProcessRegistry::default());
    let core = TurnCore {
        sink: EventSink::new(emitter.clone()),
        registry: Arc::clone(&registry),
        engine_id: "opencode".to_string(),
        run_id: run_id.to_string(),
        db: None,
        followup: None,
    };
    // The virtual registry entry the host path creates at send time.
    registry.insert(
        run_id.to_string(),
        ChildEntry {
            child: None,
            pid: 4_000_000_201,
            run_id: run_id.to_string(),
            killed: Arc::new(AtomicBool::new(false)),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin: None,
            questions: Arc::new(StdMutex::new(HashMap::new())),
            plans: Arc::new(StdMutex::new(HashMap::new())),
        },
    );
    let req = SendRequest {
        workspace: std::path::PathBuf::from("/tmp"),
        prompt: "测试提问".to_string(),
        ..Default::default()
    };
    (core, req, emitter)
}

fn events(emitter: &CollectingEmitter) -> Vec<(String, Value)> {
    let events = emitter.0.lock().unwrap().clone();
    let mut kinds = Vec::new();
    for raw in &events {
        let flushed: Value = serde_json::from_str(raw).expect("flushed batch must be JSON");
        for value in flushed.as_array().cloned().unwrap_or_else(|| vec![flushed]) {
            kinds.push((
                value
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                value.get("data").cloned().unwrap_or(Value::Null),
            ));
        }
    }
    kinds
}

async fn parked_question(registry: &ProcessRegistry) -> Value {
    // 等提问 park 进 registry,然后走 answer_question 的完整路径:读
    // parked 上下文 → reply_answers → POST /question/:id/reply。
    let mut parked = None;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        parked = registry.get("oc-test-run").and_then(|entry| {
            entry
                .questions
                .lock()
                .ok()
                .and_then(|q| q.get("que_mock").cloned())
        });
        if parked.is_some() {
            break;
        }
    }
    parked.expect("question never parked")
}

async fn reply_to_parked_question(parked: Value) {
    let context = parked.get("opencode").cloned().expect("answer context");
    let handle = opencode_server::ServerHandle::from_json(&context).expect("server handle");
    let directory = context["directory"].as_str().unwrap().to_string();
    let answers =
        reply_answers(&context["request"], &json!({ "部署到哪?": "prod" })).expect("reply answers");
    handle
        .post(
            "/question/que_mock/reply",
            &directory,
            Some(json!({ "answers": answers })),
        )
        .await
        .expect("reply post");
}

/// End-to-end against a mock `opencode serve` on an ephemeral port:
/// health → session create → prompt_async → SSE (delta + question.asked)
/// → HTTP reply → idle → Done. Proves the whole driver path without a
/// live model.
#[tokio::test]
async fn serves_a_full_question_turn_against_a_mock_server() {
    exercise_question_turn(false, false).await;
}

#[tokio::test]
async fn completed_turn_does_not_drain_a_reassigned_session() {
    exercise_question_turn(true, false).await;
}

#[tokio::test]
async fn cancelling_a_parked_question_settles_before_unlocking_updates() {
    exercise_question_turn(false, true).await;
}

async fn exercise_question_turn(reassigned: bool, cancel: bool) {
    let (reply_seen_tx, mut reply_seen) = mpsc::channel::<String>(1);
    let (listener, port) = bind_mock().await;
    let server_task = tokio::spawn(question_server(listener, reply_seen_tx));
    let (core, req, emitter) = fixture("oc-test-run");
    let registry = Arc::clone(&core.registry);
    let own = registry.get("oc-test-run").unwrap();
    let mut other = fixture("oc-successor")
        .0
        .registry
        .get("oc-successor")
        .unwrap();
    other.pid += 1;
    other
        .questions
        .lock()
        .unwrap()
        .insert("other-question".into(), json!({}));
    if reassigned {
        registry.insert_alias("ses_mock1".into(), other.clone());
    }
    let server = Arc::new(OpencodeServerState::default());
    let turn = tokio::spawn(run_server_turn_with_probe_port(
        core,
        req,
        "ccgui-no-real-opencode-test-binary".to_string(),
        server.clone(),
        server.try_begin_turn().unwrap(),
        own.killed.clone(),
        4_000_000_201,
        port,
    ));
    let parked = parked_question(&registry).await;
    let selected = std::path::Path::new("opencode");
    assert_eq!(
        server
            .with_idle_update(selected, true, async { Ok(()) })
            .await,
        Err("OPENCODE_BUSY".into())
    );
    if cancel {
        assert!(registry.kill("oc-test-run"));
        tokio::time::timeout(Duration::from_secs(5), turn)
            .await
            .unwrap()
            .unwrap();
        server_task.abort();
        assert!(events(&emitter)
            .iter()
            .any(|(k, _)| k == "question_settled"));
        assert!(registry.get("oc-test-run").is_none());
        assert!(registry.get("ses_mock1").is_none());
        assert_eq!(server.update_requires_stop(selected), Ok(false));
        return;
    }
    reply_to_parked_question(parked).await;
    turn.await.expect("turn task");
    assert_eq!(server.update_requires_stop(selected), Ok(false));
    server_task.abort();

    let kinds = events(&emitter);
    assert!(other
        .questions
        .lock()
        .unwrap()
        .contains_key("other-question"));
    if reassigned {
        assert_eq!(registry.get("ses_mock1").unwrap().run_id, "oc-successor");
    } else {
        assert!(registry.get("ses_mock1").is_none());
    }
    assert!(registry.get("oc-test-run").is_none());
    // Session announced, deltas streamed, question parked, done settled.
    assert!(
        kinds
            .iter()
            .any(|(k, d)| k == "session" && d == "ses_mock1"),
        "{kinds:?}"
    );
    let deltas: String = kinds
        .iter()
        .filter(|(k, _)| k == "delta")
        .filter_map(|(_, d)| d.as_str())
        .collect();
    assert_eq!(deltas, "先问一个问题,已收到 prod", "{kinds:?}");
    let question = kinds
        .iter()
        .find(|(k, _)| k == "question")
        .map(|(_, d)| d.clone())
        .expect("no question event");
    assert_eq!(question["requestId"], "que_mock");
    assert_eq!(
        question["input"]["questions"][0]["options"][1]["label"],
        "prod"
    );
    assert!(kinds.iter().any(|(k, _)| k == "done"), "{kinds:?}");
    assert!(!kinds.iter().any(|(k, _)| k == "error"), "{kinds:?}");

    // A direct reply leaves its parked copy for the end-of-turn drain.
    assert!(own.questions.lock().unwrap().is_empty());
    let still_parked = registry.get("oc-test-run").and_then(|entry| {
        entry
            .questions
            .lock()
            .ok()
            .and_then(|q| q.get("que_mock").cloned())
    });
    // The reply was posted directly (mirroring answer_question), which
    // does not remove the parked copy; the drain settles it afterwards.
    assert!(
        still_parked.is_none(),
        "drain must settle the parked question"
    );
    // The mock saw the reply body the driver's mapping produced.
    let reply_body = reply_seen.try_recv().expect("mock saw no reply POST");
    let reply_json: Value = serde_json::from_str(&reply_body).expect("reply body json");
    assert_eq!(reply_json, json!({ "answers": [["prod"]] }));
}

/// Hold the server at GET /event, after the driver has installed its
/// session alias but before the server acknowledges the subscription.
async fn interrupted_startup(abort: bool) {
    let (listener, port) = bind_mock().await;
    let id = if abort { "oc-abort" } else { "oc-cancel" };
    let (core, req, emitter) = fixture(id);
    let registry = Arc::clone(&core.registry);
    let killed = Arc::clone(&registry.get(id).unwrap().killed);
    let server = Arc::new(OpencodeServerState::default());
    let turn = tokio::spawn(run_server_turn_with_probe_port(
        core,
        req,
        "ccgui-no-real-opencode-test-binary".into(),
        server.clone(),
        server.try_begin_turn().unwrap(),
        Arc::clone(&killed),
        4_000_000_201,
        port,
    ));

    let mut stream = loop {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (line, _) = request(&mut socket).await;
        if line.starts_with("GET /event") {
            break socket;
        }
        if !setup_request(&mut socket, &line).await {
            assert!(line.starts_with("GET /config"), "{line}");
            respond_json(&mut socket, "{}").await;
        }
    };
    assert!(registry.get(id).is_some());
    assert!(registry.get("ses_mock1").is_some());
    if abort {
        turn.abort();
        assert!(turn.await.unwrap_err().is_cancelled());
    } else {
        killed.store(true, Ordering::SeqCst);
        open_stream(&mut stream).await;
        tokio::select! {
            result = turn => result.unwrap(),
            accepted = listener.accept() => {
                let (mut socket,_) = accepted.unwrap();
                let (line,_) = request(&mut socket).await;
                panic!("request after cancellation: {line}");
            }
        }
        let kinds = events(&emitter);
        assert_eq!(
            kinds.iter().filter(|(kind, _)| kind == "done").count(),
            1,
            "{kinds:?}"
        );
        assert!(!kinds.iter().any(|(kind, _)| kind == "error"), "{kinds:?}");
    }
    assert!(registry.get(id).is_none(), "run entry still reserved");
    assert!(
        registry.get("ses_mock1").is_none(),
        "session alias still reserved"
    );
}

#[tokio::test]
async fn cancellation_during_subscription_does_not_submit_a_prompt() {
    tokio::time::timeout(Duration::from_secs(6), interrupted_startup(false))
        .await
        .unwrap();
}

#[tokio::test]
async fn abort_during_subscription_releases_both_registry_keys() {
    tokio::time::timeout(Duration::from_secs(6), interrupted_startup(true))
        .await
        .unwrap();
}

#[test]
fn parses_context_windows_from_merged_config() {
    let config = json!({
        "provider": {
            "qf": { "models": {
                "deepseek-v4.1-flash": {
                    "limit": { "context": 1_048_576, "output": 393_216 }
                },
                "no-limit": {}
            }},
            "opencode": { "models": {
                "big-pickle": { "limit": { "context": 200_000 } }
            }}
        }
    });
    let windows = parse_context_windows(&config);
    assert_eq!(windows.get("qf/deepseek-v4.1-flash"), Some(&1_048_576));
    assert_eq!(windows.get("opencode/big-pickle"), Some(&200_000));
    assert_eq!(windows.get("qf/no-limit"), None);
    assert!(parse_context_windows(&json!({})).is_empty());
    // The mock server's unmocked reply must not match or panic.
    assert!(parse_context_windows(&json!({ "error": "unmocked" })).is_empty());
}

#[test]
fn parses_context_windows_from_v2_config_documents() {
    // v2 returns an array of config documents (lowest priority first) and
    // spells the provider map `providers`.
    let config = json!([
        { "type": "document", "path": "a", "info": { "providers": {
            "qf": { "models": { "m": { "limit": { "context": 100 } } } }
        }}},
        { "type": "directory", "path": "ignored" },
        { "type": "document", "path": "b", "info": { "providers": {
            "qf": { "models": { "m": { "limit": { "context": 456 } } } }
        }}},
    ]);
    let windows = parse_context_windows(&config);
    assert_eq!(windows.get("qf/m"), Some(&456));
}

fn v2_form() -> Value {
    json!({
        "id": "frm_1",
        "sessionID": "ses_1",
        "title": "部署",
        "fields": [
            { "key": "target", "type": "string", "title": "目标", "options": [
                { "value": "staging", "label": "预发" },
                { "value": "prod", "label": "生产" },
            ]},
            { "key": "components", "type": "multiselect", "title": "组件", "options": [
                { "value": "api", "label": "API" },
                { "value": "web", "label": "Web" },
            ]},
            { "key": "dry", "type": "boolean", "title": "演练" },
            { "key": "replicas", "type": "integer", "title": "副本数" },
        ],
    })
}

#[test]
fn renders_v2_form_fields_as_question_card() {
    let questions = form_questions(&v2_form());
    assert_eq!(questions.len(), 4);
    assert_eq!(questions[0]["question"], "目标");
    assert_eq!(questions[0]["options"][1]["label"], "生产");
    assert_eq!(questions[1]["multiSelect"], true);
    assert_eq!(questions[2]["options"][1]["label"], "false");
}

#[test]
fn form_reply_maps_labels_to_values_and_converts_types() {
    let answers = json!({
        "target": "生产",
        "components": ["API", "Web"],
        "dry": "false",
        "replicas": "3",
    });
    let body = form_reply_body(&v2_form(), &answers).expect("reply body");
    assert_eq!(body["answer"]["target"], "prod");
    assert_eq!(body["answer"]["components"], json!(["api", "web"]));
    assert_eq!(body["answer"]["dry"], json!(false));
    assert_eq!(body["answer"]["replicas"], json!(3));
    // Free-form text with no matching option passes through.
    let free = form_reply_body(&v2_form(), &json!({ "target": "canary" })).expect("reply");
    assert_eq!(free["answer"]["target"], "canary");
}

#[test]
fn v2_forms_keep_field_identity_and_reject_ambiguous_booleans() {
    let form = json!({"fields":[
        {"key":"start","type":"string","description":"City","required":true},
        {"key":"end","type":"string","description":"City","required":true},
        {"key":"note","type":"string","required":false},
        {"key":"ok","type":"boolean"}
    ]});
    let questions = form_questions(&form);
    assert_eq!(questions[0]["answerKey"], "start");
    assert_eq!(questions[1]["answerKey"], "end");
    assert_eq!(questions[0]["required"], true);
    assert_eq!(questions[2]["required"], false);
    assert_eq!(questions[3]["allowOther"], false);
    let answers = json!({"start":"Paris","end":"London","ok":"true"});
    assert_eq!(
        form_reply_body(&form, &answers),
        Some(json!({"answer":{
            "start":"Paris","end":"London","ok":true
        }}))
    );
    assert!(form_reply_body(&form, &json!({"start":"Paris","end":"London","ok":"是"})).is_none());
}

#[test]
fn sse_delimiters_accept_lf_and_crlf() {
    assert!(sse_frame_complete(b"a\n\n"));
    assert!(sse_frame_complete(b"data: x\r\n\r\n"));
    assert!(!sse_frame_complete(b"data: partial\r\n\r"));
}

#[tokio::test]
async fn form_and_permission_reply_failures_interrupt_the_session_and_settle() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (core, _, _) = fixture("test");
    core.registry.rekey("test", "ses_1".into());
    let form = json!({"type":"form.created","data":{"form":{
        "id":"frm_1","sessionID":"ses_1","fields":[{"key":"a","type":"string","hidden":true}]
    }}});
    let permission = json!({"type":"permission.asked","data":{"id":"req_1","sessionID":"ses_1"}});
    let permission_v1 =
        json!({"type":"permission.asked","properties":{"id":"req_1","sessionID":"ses_1"}});
    for (event, api, route) in [
        (&form, "v2", "DELETE /api/session/ses_1/form/frm_1 HTTP/1.1"),
        (
            &permission,
            "v2",
            "POST /api/session/ses_1/permission/req_1/reply HTTP/1.1",
        ),
        (
            &permission_v1,
            "v1",
            "POST /permission/req_1/reply?directory= HTTP/1.1",
        ),
    ] {
        for fail in [false, true] {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let handle = ServerHandle::from_json(&json!({
                "origin":format!("http://{}",listener.local_addr().unwrap()),"api":api
            }))
            .unwrap();
            let responses = tokio::spawn(async move {
                let mut paths = Vec::new();
                for index in 0..if fail { 2 } else { 1 } {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut line = String::new();
                    BufReader::new(&mut socket)
                        .read_line(&mut line)
                        .await
                        .unwrap();
                    paths.push(line.trim().to_string());
                    let status = if fail && index == 0 {
                        "500 Error"
                    } else {
                        "204 No Content"
                    };
                    socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                }
                paths
            });
            let mut state = TurnState::new(Some("ses_1".into()));
            let mut view = TurnView::default();
            handle_server_event(&core, &mut state, &mut view, event, &handle, "", "once").await;
            assert_eq!(state.saw_error, fail, "{route}");
            assert_eq!(view.turn_ended, fail, "{route}");
            let paths = tokio::time::timeout(Duration::from_secs(3), responses)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(paths[0], route);
            if fail {
                let interrupt = if api == "v2" {
                    "POST /api/session/ses_1/interrupt HTTP/1.1"
                } else {
                    "POST /session/ses_1/abort?directory= HTTP/1.1"
                };
                assert_eq!(paths[1], interrupt);
            }
        }
    }
}

#[test]
fn event_session_id_reads_v2_frames() {
    assert_eq!(
        event_session_id(&json!({ "data": { "sessionID": "ses_1" } })),
        Some("ses_1")
    );
    assert_eq!(
        event_session_id(&json!({ "data": { "form": { "sessionID": "ses_2" } } })),
        Some("ses_2")
    );
    assert_eq!(
        event_session_id(&json!({ "properties": { "sessionID": "ses_3" } })),
        Some("ses_3")
    );
    assert_eq!(
        event_session_id(&json!({ "type": "server.connected" })),
        None
    );
}

#[test]
fn v2_usage_sums_token_buckets() {
    let usage = v2_usage(&json!({
        "input": 10, "output": 5, "reasoning": 2,
        "cache": { "read": 3, "write": 1 }
    }));
    assert_eq!(usage["input_tokens"], 10);
    assert_eq!(usage["output_tokens"], 5);
    assert_eq!(usage["reasoning_tokens"], 2);
    assert_eq!(usage["cache_read_input_tokens"], 3);
    assert_eq!(usage["cache_creation_input_tokens"], 1);
    assert_eq!(usage["total_tokens"], 21);
}

#[test]
fn attaches_the_window_only_when_usage_omits_it() {
    let mut windows = HashMap::new();
    windows.insert("qf/deepseek-v4.1-flash".to_string(), 1_048_576u64);
    let info = json!({ "providerID": "qf", "modelID": "deepseek-v4.1-flash" });

    let usage = attach_context_window(json!({ "input": 12018, "output": 50 }), &info, &windows);
    assert_eq!(usage["model_context_window"], 1_048_576);

    // An engine-reported window wins; an unknown model stays untouched.
    let reported = attach_context_window(
        json!({ "input": 1, "model_context_window": 200_000 }),
        &info,
        &windows,
    );
    assert_eq!(reported["model_context_window"], 200_000);
    let unknown = attach_context_window(
        json!({ "input": 1 }),
        &json!({ "providerID": "other", "modelID": "x" }),
        &windows,
    );
    assert!(unknown.get("model_context_window").is_none());
}

#[test]
fn error_messages_come_out_of_nested_shapes() {
    assert_eq!(
        extract_error_message(&json!({
            "error": { "name": "APIError", "data": { "message": "invalid x-api-key" } }
        })),
        Some("invalid x-api-key".to_string())
    );
    assert_eq!(
        extract_error_message(&json!({ "error": "plain" })),
        Some("plain".to_string())
    );
    assert_eq!(extract_error_message(&json!({})), None);
}

#[test]
fn bypass_approval_is_scoped_to_the_session_or_the_individual_ask() {
    assert_eq!(permission_reply(ApiFlavor::V1, Some("bypass")), "always");
    assert_eq!(permission_reply(ApiFlavor::V2, Some("bypass")), "once");
    // Every other mode (and unresolved/unknown values) approves each
    // ask individually; the engine trait already falls back to "auto".
    for api in [ApiFlavor::V1, ApiFlavor::V2] {
        for permission in [Some("auto"), Some("plan"), Some("manual"), None] {
            assert_eq!(permission_reply(api, permission), "once");
        }
    }
}

#[test]
fn v2_session_agent_returns_to_build_after_plan() {
    assert_eq!(session_agent(Some("plan")), "plan");
    assert_eq!(session_agent(Some("auto")), "build");
    assert_eq!(session_agent(Some("bypass")), "build");
    assert_eq!(session_agent(None), "build");
}

async fn project(api: ApiFlavor, frames: Vec<Value>) -> Vec<(String, Value)> {
    let (core, _, emitter) = fixture("oc-project");
    let mut state = TurnState::new(Some("s1".into()));
    let server =
        ServerHandle::from_json(&json!({"origin":"http://127.0.0.1:0","api":api.as_str()}))
            .unwrap();
    let mut view = TurnView::default();
    view.context_windows.insert("fixture/model".into(), 32000);
    for event in frames {
        handle_server_event(&core, &mut state, &mut view, &event, &server, "", "once").await;
    }
    assert!(view.turn_ended);
    assert!(view.saw_content);
    assert_eq!(view.last_usage.unwrap()["model_context_window"], 32000);
    core.sink.flush();
    events(&emitter)
}

#[tokio::test]
async fn v1_and_v2_preserve_text_reasoning_and_model_usage() {
    let v1=project(ApiFlavor::V1,vec![
        json!({"type":"message.part.updated","properties":{"part":{"id":"p1","messageID":"m1","type":"reasoning"}}}),
        json!({"type":"message.part.delta","properties":{"messageID":"m1","partID":"p1","delta":"思考"}}),
        json!({"type":"message.part.delta","properties":{"messageID":"m2","partID":"p1","delta":"正文😀"}}),
        json!({"type":"message.updated","properties":{"info":{"role":"assistant","providerID":"fixture","modelID":"model","tokens":{"input_tokens":7}}}}),
        json!({"type":"session.status","properties":{"status":{"type":"idle"}}}),
    ]).await;
    let v2=project(ApiFlavor::V2,vec![
        json!({"type":"session.step.started","data":{"model":{"id":"model","providerID":"fixture"}}}),
        json!({"type":"session.reasoning.delta","data":{"delta":"思考"}}),
        json!({"type":"session.text.delta","data":{"delta":"正文😀"}}),
        json!({"type":"session.step.ended","data":{"tokens":{"input":7}}}),
        json!({"type":"session.execution.succeeded"}),
    ]).await;

    for stream in [v1, v2] {
        assert_eq!(stream.len(), 3, "{stream:?}");
        assert_eq!(stream[0], ("thinking".into(), json!("思考")));
        assert_eq!(stream[1], ("delta".into(), json!("正文😀")));
        assert_eq!(stream[2].0, "usage");
        assert_eq!(stream[2].1["input_tokens"], 7);
        assert_eq!(stream[2].1["model_context_window"], 32000);
    }
}
