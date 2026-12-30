use super::*;
use crate::engine::{registry::ChildEntry, ProcessRegistry};
use crate::event_sink::EventSink;
use std::sync::Mutex as StdMutex;
mod mock_server;
mod submission;
use mock_server::*;
struct CollectingEmitter(StdMutex<Vec<String>>);
impl crate::event_sink::Emit for CollectingEmitter {
    fn emit_json(&self, _name: &str, raw_json: &str) {
        self.0.lock().unwrap().push(raw_json.to_string());
    }
}

#[tokio::test]
async fn v1_message_updated_normalizes_nested_cache_and_preserves_missing_output() {
    use crate::event_sink::{Emit, EventSink};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Sink(Mutex<Vec<Value>>);
    impl Emit for Sink {
        fn emit_json(&self, _: &str, raw: &str) {
            self.0
                .lock()
                .unwrap()
                .extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
        }
    }
    let sink = Arc::new(Sink::default());
    let core = TurnCore {
        sink: EventSink::new(sink.clone()),
        registry: Arc::default(),
        engine_id: "opencode".into(),
        run_id: "test".into(),
        db: None,
        followup: None,
    };
    let server = ServerHandle::from_json(&json!({
        "origin":"http://127.0.0.1:1", "api":"v1"
    }))
    .unwrap();
    let mut state = TurnState::new(Some("ses_1".into()));
    let mut view = TurnView::default();
    for (index, tokens) in [
        json!({"input":40,"output":20,"cache":{"read":50,"write":10}}),
        json!({"input":40}),
        json!({"input":40,"output":0,"cache":{"read":0}}),
        json!({"output":20,"cache":{"read":50}}),
    ].into_iter().enumerate() {
        handle_server_event(
            &core,
            &mut state,
            &mut view,
            &json!({"type":"message.updated","properties":{"info":{
                "id":format!("msg_{index}"),"role":"assistant","tokens":tokens
            }}}),
            &server,
            "",
            "once",
        )
        .await;
    }
    for _ in 0..2 {
        handle_server_event(
            &core, &mut state, &mut view,
            &json!({"type":"message.updated","properties":{"info":{
                "id":"missing","role":"assistant","time":{"completed":123}
            }}}),
            &server, "", "once",
        ).await;
    }
    core.sink.flush();
    let events = sink.0.lock().unwrap();
    let usages = events
        .iter()
        .filter(|event| event["kind"] == "usage")
        .map(|event| &event["data"])
        .collect::<Vec<_>>();
    assert_eq!(usages.len(), 5);
    assert_eq!(usages[4], &json!({"usage_step_id":"missing"}));
    assert_eq!(usages[0]["input_tokens"], 40);
    assert_eq!(usages[0]["cache_read_input_tokens"], 50);
    assert_eq!(usages[0]["cache_creation_input_tokens"], 10);
    assert_eq!(usages[0]["total_tokens"], 120);
    assert!(usages[1].get("cache_read_input_tokens").is_none());
    assert!(usages[1].get("output_tokens").is_none());
    assert_eq!(usages[2]["cache_read_input_tokens"], 0);
    assert_eq!(usages[2]["output_tokens"], 0);
    assert!(usages[3].get("input_tokens").is_none());
    assert_eq!(view.last_usage.as_ref(), Some(usages[3]));
}

#[tokio::test]
async fn v2_step_ended_without_tokens_emits_boundary_without_replacing_last_usage() {
    use crate::event_sink::{Emit, EventSink};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Sink(Mutex<Vec<Value>>);
    impl Emit for Sink {
        fn emit_json(&self, _: &str, raw: &str) {
            self.0
                .lock()
                .unwrap()
                .extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
        }
    }
    let sink = Arc::new(Sink::default());
    let core = TurnCore {
        sink: EventSink::new(sink.clone()),
        registry: Arc::default(),
        engine_id: "opencode".into(),
        run_id: "test".into(),
        db: None,
        followup: None,
    };
    let server =
        ServerHandle::from_json(&json!({"origin":"http://127.0.0.1:1","api":"v2"})).unwrap();
    let mut state = TurnState::new(Some("ses_1".into()));
    let mut view = TurnView::default();
    handle_server_event(
        &core,
        &mut state,
        &mut view,
        &json!({"type":"session.step.ended"}),
        &server,
        "",
        "once",
    )
    .await;
    handle_server_event(&core, &mut state, &mut view, &json!({"type":"session.step.ended","data":{"stepID":"a","tokens":{"input":100,"output":30,"cache":{"read":10}}}}), &server, "", "once").await;
    core.sink.flush();
    let events = sink.0.lock().unwrap();
    let usages = events
        .iter()
        .filter(|event| event["kind"] == "usage")
        .collect::<Vec<_>>();
    assert_eq!(usages.len(), 2);
    assert_eq!(usages[0]["data"], json!({}));
    assert_eq!(usages[1]["data"]["usage_step_id"], "a");
    assert_eq!(usages[1]["data"]["output_tokens"], 30);
    assert_eq!(usages[1]["data"]["cache_read_input_tokens"], 10);
    assert_eq!(view.last_usage.as_ref(), Some(&usages[1]["data"]));
}

#[tokio::test]
async fn v1_replayed_message_usage_is_deduplicated_by_message_id() {
    use crate::event_sink::{Emit, EventSink};
    use std::sync::Mutex;
    #[derive(Default)]
    struct Sink(Mutex<Vec<Value>>);
    impl Emit for Sink {
        fn emit_json(&self, _: &str, raw: &str) {
            self.0.lock().unwrap().extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
        }
    }
    let sink = Arc::new(Sink::default());
    let core = TurnCore { sink: EventSink::new(sink.clone()), registry: Arc::default(),
        engine_id: "opencode".into(), run_id: "test".into(), db: None, followup: None };
    let server = ServerHandle::from_json(&json!({"origin":"http://127.0.0.1:1","api":"v1"})).unwrap();
    let (mut state, mut view) = (TurnState::new(Some("ses_1".into())), TurnView::default());
    for (id, input) in [("msg_a", 50), ("msg_a", 50), ("msg_b", 63)] {
        handle_server_event(&core, &mut state, &mut view, &json!({"type":"message.updated","properties":{"info":{"id":id,"role":"assistant","tokens":{"input":input}}}}), &server, "", "once").await;
    }
    core.sink.flush();
    let events = sink.0.lock().unwrap();
    let usages = events.iter().filter(|event| event["kind"] == "usage").collect::<Vec<_>>();
    assert_eq!(usages.len(), 2);
    assert_eq!(usages[0]["data"]["input_tokens"], 50);
    assert_eq!(usages[1]["data"]["input_tokens"], 63);
}

#[tokio::test]
async fn v1_updated_message_usage_replaces_earlier_snapshot() {
    use crate::event_sink::{Emit, EventSink};
    use std::sync::Mutex;
    #[derive(Default)]
    struct Sink(Mutex<Vec<Value>>);
    impl Emit for Sink {
        fn emit_json(&self, _: &str, raw: &str) {
            self.0.lock().unwrap().extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
        }
    }
    let sink = Arc::new(Sink::default());
    let core = TurnCore { sink: EventSink::new(sink.clone()), registry: Arc::default(),
        engine_id: "opencode".into(), run_id: "test".into(), db: None, followup: None };
    let server = ServerHandle::from_json(&json!({"origin":"http://127.0.0.1:1","api":"v1"})).unwrap();
    let (mut state, mut view) = (TurnState::new(Some("ses_1".into())), TurnView::default());
    for input in [50, 63] {
        handle_server_event(&core, &mut state, &mut view, &json!({"type":"message.updated","properties":{"info":{"id":"msg_a","role":"assistant","tokens":{"input":input}}}}), &server, "", "once").await;
    }
    core.sink.flush();
    let events = sink.0.lock().unwrap();
    let usages = events.iter().filter(|event| event["kind"] == "usage").collect::<Vec<_>>();
    assert_eq!(usages.len(), 2);
    assert_eq!(usages[0]["data"]["input_tokens"], 50);
    assert_eq!(usages[1]["data"]["input_tokens"], 63);
    assert_eq!(view.last_usage.as_ref(), Some(&usages[1]["data"]));
}

#[tokio::test]
async fn v1_usage_reports_carry_the_assistant_message_id_as_usage_step_id() {
    use crate::event_sink::{Emit, EventSink};
    use std::sync::Mutex;
    #[derive(Default)]
    struct Sink(Mutex<Vec<Value>>);
    impl Emit for Sink {
        fn emit_json(&self, _: &str, raw: &str) {
            self.0.lock().unwrap().extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
        }
    }
    let sink = Arc::new(Sink::default());
    let core = TurnCore { sink: EventSink::new(sink.clone()), registry: Arc::default(),
        engine_id: "opencode".into(), run_id: "test".into(), db: None, followup: None };
    let server = ServerHandle::from_json(&json!({"origin":"http://127.0.0.1:1","api":"v1"})).unwrap();
    let (mut state, mut view) = (TurnState::new(Some("ses_1".into())), TurnView::default());
    for (id, input) in [("msg_a", 50), ("msg_a", 63), ("msg_b", 70)] {
        handle_server_event(&core, &mut state, &mut view, &json!({"type":"message.updated","properties":{"info":{"id":id,"role":"assistant","tokens":{"input":input}}}}), &server, "", "once").await;
    }
    core.sink.flush();
    let events = sink.0.lock().unwrap();
    let usages = events.iter().filter(|event| event["kind"] == "usage").collect::<Vec<_>>();
    assert_eq!(usages.len(), 3);
    assert_eq!(usages[0]["data"]["usage_step_id"], "msg_a");
    assert_eq!(usages[1]["data"]["usage_step_id"], "msg_a");
    assert_eq!(usages[1]["data"]["input_tokens"], 63);
    assert_eq!(usages[2]["data"]["usage_step_id"], "msg_b");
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

async fn reply_to_parked_question(registry: &ProcessRegistry) {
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
    let parked = parked.expect("question never parked");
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
    exercise_question_turn(false).await;
}

#[tokio::test]
async fn completed_turn_does_not_drain_a_reassigned_session() {
    exercise_question_turn(true).await;
}

async fn exercise_question_turn(reassigned: bool) {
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
    let turn = tokio::spawn(run_server_turn_with_probe_port(
        core,
        req,
        "ccgui-no-real-opencode-test-binary".to_string(),
        Arc::new(OpencodeServerState::default()),
        Arc::new(AtomicBool::new(false)),
        4_000_000_201,
        port,
    ));
    reply_to_parked_question(&registry).await;
    turn.await.expect("turn task");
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
    let turn = tokio::spawn(run_server_turn_with_probe_port(
        core,
        req,
        "ccgui-no-real-opencode-test-binary".into(),
        Arc::new(OpencodeServerState::default()),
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
    use crate::event_sink::{Emit, EventSink};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    struct Sink;
    impl Emit for Sink {
        fn emit_json(&self, _: &str, _: &str) {}
    }
    let core = TurnCore {
        sink: EventSink::new(Arc::new(Sink)),
        registry: Arc::default(),
        engine_id: "opencode".into(),
        run_id: "test".into(),
        db: None,
        followup: None,
    };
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
fn scoped_frames_require_their_own_session_id_and_no_conflicts() {
    for frame in [
        json!({"type":"message.updated","properties":{"sessionID":"s1","info":{}}}),
        json!({"type":"message.part.updated","properties":{"sessionID":"s1","part":{}}}),
        json!({"type":"message.part.delta","properties":{"part":{"sessionID":"s1"}}}),
        json!({"type":"message.part.delta","data":{"sessionID":"s1"}}),
        json!({"type":"message.updated","properties":{"sessionID":"s1","info":{"sessionID":"s2"}}}),
        json!({"type":"message.part.updated","properties":{"sessionID":"s2","part":{"sessionID":"s1"}}}),
        json!({"type":"message.part.delta","properties":{"sessionID":"s1"},"data":{"sessionID":"s2"}}),
        json!({"type":"form.created","data":{"sessionID":"s1","form":{"sessionID":"s2"}}}),
    ] {
        assert_eq!(event_session_id(&frame), None, "{frame}");
    }
    for bad in [
        Value::Null,
        json!(""),
        json!("   "),
        json!(1),
        json!(["s1"]),
    ] {
        let frame = json!({"type":"message.updated","properties":{"info":{"sessionID":bad}}});
        assert_eq!(event_session_id(&frame), None, "{frame}");
    }
    let duplicate = json!({"type":"message.updated","properties":{
        "sessionID":"s1","info":{"sessionID":"s1"}
    }});
    assert_eq!(event_session_id(&duplicate), Some("s1"));
}

#[test]
fn v2_usage_sums_token_buckets() {
    let usage = normalize_usage(&json!({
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
fn malformed_token_buckets_cannot_fabricate_zero_or_overflow() {
    let usage = normalize_usage(&json!({"input": 1, "output": 10, "cache":{"read": -1}}));
    assert!(usage.get("cache_read_input_tokens").is_none());
    let usage = normalize_usage(&json!({"input": u64::MAX, "output": 10}));
    assert_eq!(usage["total_tokens"], 10);
    assert_eq!(normalize_usage(&json!({})), json!({}));
}

#[test]
fn v2_usage_preserves_absent_and_explicit_zero_cache_counters() {
    let absent = normalize_usage(&json!({ "input": 10, "output": 5 }));
    assert!(absent.get("cache_read_input_tokens").is_none());

    let reported_zero = normalize_usage(&json!({
        "input": 10, "output": 5, "cache": { "read": 0 }
    }));
    assert_eq!(reported_zero["cache_read_input_tokens"], 0);
    assert!(reported_zero.get("cache_creation_input_tokens").is_none());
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
    use tokio::io::AsyncWriteExt;

    // Exercise the actual global SSE subscription before projecting to the sink.
    let (listener, port) = bind_mock().await;
    let server = ServerHandle::from_json(&json!({
        "origin": format!("http://127.0.0.1:{port}"), "api": api.as_str()
    }))
    .unwrap();
    let (mut rx, ready) = spawn_event_stream(&server, "/test", "s1".into());
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .expect("SSE subscription timed out")
        .unwrap();
    request(&mut socket).await;
    open_stream(&mut socket).await;
    assert!(ready.await.unwrap());
    for frame in frames {
        let data = format!("data: {frame}\n\n");
        let chunk = format!("{:x}\r\n{data}\r\n", data.len());
        socket.write_all(chunk.as_bytes()).await.unwrap();
    }
    socket.write_all(b"0\r\n\r\n").await.unwrap();

    let (core, _, emitter) = fixture("oc-project");
    let mut state = TurnState::new(Some("s1".into()));
    let mut view = TurnView::default();
    view.context_windows.insert("fixture/model".into(), 32000);
    while let Some(event) = rx.recv().await {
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
        json!({"type":"message.part.updated","properties":{"part":{"sessionID":"s1","id":"p1","messageID":"m1","type":"reasoning"}}}),
        json!({"type":"message.part.delta","properties":{"sessionID":"s1","messageID":"m1","partID":"p1","delta":"思考"}}),
        json!({"type":"message.part.delta","properties":{"sessionID":"s1","messageID":"m2","partID":"p1","delta":"正文😀"}}),
        json!({"type":"message.updated","properties":{"info":{"sessionID":"s1","role":"assistant","providerID":"fixture","modelID":"model","tokens":{"input_tokens":7}}}}),
        json!({"type":"session.status","properties":{"sessionID":"s1","status":{"type":"idle"}}}),
    ]).await;
    let v2=project(ApiFlavor::V2,vec![
        json!({"type":"session.step.started","data":{"sessionID":"s1","model":{"id":"model","providerID":"fixture"}}}),
        json!({"type":"session.reasoning.delta","data":{"sessionID":"s1","delta":"思考"}}),
        json!({"type":"session.text.delta","data":{"sessionID":"s2","delta":"foreign"}}),
        json!({"type":"session.text.delta","data":{"sessionID":"s1","delta":"正文😀"}}),
        json!({"type":"session.step.ended","data":{"sessionID":"s2","tokens":{"input":99}}}),
        json!({"type":"session.step.ended","data":{"sessionID":"s1","tokens":{"input":7}}}),
        json!({"type":"session.execution.succeeded","data":{"sessionID":"s1"}}),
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

#[tokio::test]
async fn v1_raw_sse_isolates_interleaved_parts_and_message_revisions() {
    let message = |session: &str, id: &str, tokens: Value| {
        json!({"type":"message.updated","properties":{"info":{
            "sessionID":session, "id":id, "role":"assistant",
            "providerID":"fixture","modelID":"model","tokens":tokens
        }}})
    };
    let tokens = json!({"input":90,"cache":{"read":10},"output":20,"reasoning":10,"total":120});
    let stream = project(ApiFlavor::V1, vec![
        json!({"type":"message.part.updated","properties":{"part":{
            "sessionID":"s1","messageID":"m1","id":"p1","type":"reasoning"
        }}}),
        json!({"type":"message.part.updated","properties":{"part":{
            "sessionID":"s2","messageID":"m1","id":"p1","type":"text"
        }}}),
        json!({"type":"message.part.delta","properties":{"sessionID":"s2","messageID":"m1","partID":"p1","delta":"foreign"}}),
        json!({"type":"message.part.delta","properties":{"sessionID":"s1","messageID":"m1","partID":"p1","delta":"plan"}}),
        json!({"type":"message.part.updated","properties":{"part":{
            "sessionID":"s1","messageID":"m1","id":"p2","type":"tool","tool":"read","state":{"status":"running"}
        }}}),
        json!({"type":"message.part.delta","properties":{
            "sessionID":"s1","messageID":"m1","partID":"p2","field":"state.input","delta":"tool argument"
        }}),
        json!({"type":"message.part.delta","properties":{"sessionID":"s1","messageID":"m1","partID":"p3","delta":"reply"}}),
        message("s1", "m1", json!({"output":1})),
        message("s2", "m1", json!({"output":99})),
        json!({"type":"message.updated","properties":{"sessionID":"s1","info":{
            "sessionID":"s2","role":"assistant","id":"m1","tokens":{"output":88}
        }}}),
        json!({"type":"message.updated","properties":{"sessionID":"s1","info":{
            "role":"assistant","id":"m1","tokens":{"output":77}
        }}}),
        message("s1", "m1", tokens.clone()),
        message("s1", "m1", tokens.clone()),
        message("s1", "m2", tokens),
        json!({"type":"session.status","properties":{"sessionID":"s1","status":{"type":"idle"}}}),
    ]).await;

    assert_eq!(stream.len(), 6, "{stream:?}");
    assert_eq!(stream[0], ("thinking".into(), json!("plan")));
    assert_eq!(
        stream[1],
        ("message".into(), json!({"role":"tool","text":"read"}))
    );
    assert_eq!(stream[2], ("delta".into(), json!("reply")));
    let first = json!({
        "usage_step_id":"m1","output_tokens":1,"total_tokens":1,"model_context_window":32000
    });
    assert_eq!(stream[3], ("usage".into(), first));
    for (event, id) in stream[4..].iter().zip(["m1", "m2"]) {
        let expected = json!({
            "usage_step_id":id,"input_tokens":90,"output_tokens":20,"reasoning_tokens":10,
            "cache_read_input_tokens":10,"total_tokens":120,"model_context_window":32000
        });
        assert_eq!(event, &("usage".into(), expected));
    }
}
