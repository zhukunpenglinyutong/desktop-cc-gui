use super::super::questions::{async_question_cards, question_cards};
use super::*;

fn parked(rpc_id: Value, ids: Value) -> Value {
    json!({ "rpcId": rpc_id, "ids": ids })
}

#[test]
fn answer_frame_keys_a_single_choice_by_the_servers_question_id() {
    let frame = answer_frame(
        &parked(json!(7), json!({ "Which one?": "q1" })),
        Some(&json!({ "Which one?": "Alpha" })),
    )
    .unwrap();
    assert_eq!(frame["jsonrpc"], json!("2.0"));
    assert_eq!(frame["id"], json!(7));
    assert_eq!(
        frame["result"],
        json!({ "answers": { "q1": { "answers": ["Alpha"] } } })
    );
}

#[test]
fn answer_frame_keeps_every_label_of_a_multi_select() {
    let frame = answer_frame(
        &parked(json!("rpc-9"), json!({ "Layers?": "q9" })),
        Some(&json!({ "Layers?": ["ui", "engine"] })),
    )
    .unwrap();
    // The id is echoed verbatim: the CLI correlates on its own token, which
    // may be a string or a number.
    assert_eq!(frame["id"], json!("rpc-9"));
    assert_eq!(
        frame["result"]["answers"]["q9"]["answers"],
        json!(["ui", "engine"])
    );
}

#[test]
fn answer_frame_rejects_an_answer_to_a_question_that_was_never_asked() {
    let error = answer_frame(
        &parked(json!(1), json!({ "Which one?": "q1" })),
        Some(&json!({ "Something else?": "Alpha" })),
    )
    .unwrap_err();
    assert!(error.contains("Something else?"), "{error}");
}

#[test]
fn answer_frame_rejects_a_non_object_answer_map() {
    let error = answer_frame(&parked(json!(1), json!({})), Some(&json!(["Alpha"]))).unwrap_err();
    assert!(error.contains("object"), "{error}");
}

#[test]
fn answer_frame_settles_a_dismissed_card_with_an_empty_answer() {
    // A dismissal is not an error: the model must be able to move on, and
    // an empty answer map is the protocol's way of saying "nothing chosen".
    let frame = answer_frame(&parked(json!(3), json!({ "Which one?": "q1" })), None).unwrap();
    assert_eq!(frame["id"], json!(3));
    assert_eq!(frame["result"], json!({ "answers": {} }));
}

#[test]
fn answer_frame_reports_a_single_question_answered_with_null_as_empty() {
    let frame = answer_frame(
        &parked(json!(3), json!({ "Which one?": "q1" })),
        Some(&json!({ "Which one?": null })),
    )
    .unwrap();
    assert_eq!(frame["result"]["answers"]["q1"], json!({ "answers": [] }));
}

#[test]
fn question_cards_synthesise_missing_headers_and_options() {
    let params = json!({
        "itemId": "item-1",
        "questions": [
            {
                "id": "q1",
                "question": "Which one?",
                "options": [
                    { "label": "Alpha" },
                    { "label": "Beta", "description": "the second one" },
                ],
            },
            { "id": "q2", "question": "  And then?  " },
        ],
    });
    let (cards, ids) = question_cards(&params);
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[0]["question"], json!("Which one?"));
    assert_eq!(cards[0]["header"], json!("Q1"));
    assert_eq!(cards[0]["options"][0], json!({ "label": "Alpha" }));
    assert_eq!(
        cards[0]["options"][1],
        json!({ "label": "Beta", "description": "the second one" })
    );
    // Codex asks single-choice questions: an absent flag is what the card
    // already reads as, so it must not be synthesised.
    assert!(cards[0].get("multiSelect").is_none());
    assert_eq!(cards[1]["question"], json!("And then?"));
    assert_eq!(cards[1]["header"], json!("Q2"));
    assert_eq!(cards[1]["options"], json!([]));
    assert_eq!(ids, json!({ "Which one?": "q1", "And then?": "q2" }));
}

#[test]
fn question_cards_skip_questions_the_card_cannot_ask() {
    let params = json!({
        "questions": [
            { "id": "q1", "question": "   " },
            { "question": "no id" },
            { "id": "q3", "question": "Real?" },
        ],
    });
    let (cards, ids) = question_cards(&params);
    assert_eq!(cards.len(), 1);
    // The header stays tied to the question's position in the request, so a
    // skipped one still shifts the numbering the protocol implies.
    assert_eq!(cards[0]["header"], json!("Q3"));
    assert_eq!(ids, json!({ "Real?": "q3" }));
}

#[test]
fn async_question_cards_project_titles_and_string_options() {
    let cards = async_question_cards(&json!({
        "questions": [
            { "title": "  Which route?  ", "options": ["Direct", "Queue"] },
            { "title": "Free-form?", "options": null },
            { "title": "   ", "options": ["ignored"] },
        ],
    }));
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[0]["question"], json!("Which route?"));
    assert_eq!(cards[0]["header"], json!("Q1"));
    assert_eq!(
        cards[0]["options"],
        json!([{ "label": "Direct" }, { "label": "Queue" }])
    );
    assert_eq!(cards[1]["question"], json!("Free-form?"));
    assert_eq!(cards[1]["options"], json!([]));
}

#[test]
fn async_answer_request_steers_the_live_turn_with_the_call_id() {
    let parked = json!({
        "callId": "call_123",
        "threadId": "thread_1",
        "turnId": "turn_1",
        "questions": [{ "question": "Which route?", "options": [{ "label": "Direct" }] }],
    });
    let frame = async_answer_request(
        &parked,
        "ccgui-async-question-7",
        Some(&json!({ "Which route?": "Direct" })),
    )
    .unwrap();
    assert_eq!(frame["jsonrpc"], json!("2.0"));
    assert_eq!(frame["id"], json!("ccgui-async-question-7"));
    assert_eq!(frame["method"], json!("turn/steer"));
    assert_eq!(frame["params"]["threadId"], json!("thread_1"));
    assert_eq!(frame["params"]["expectedTurnId"], json!("turn_1"));
    let text = frame["params"]["input"][0]["text"]
        .as_str()
        .expect("steering input is text");
    assert!(text.contains("call_123"));
    assert!(text.contains("Which route?"));
    assert!(text.contains("Direct"));
}

#[test]
fn async_answer_request_rejects_unknown_question_titles() {
    let parked = json!({
        "callId": "call_123",
        "threadId": "thread_1",
        "turnId": "turn_1",
        "questions": [{ "question": "Which route?" }],
    });
    let error = async_answer_request(
        &parked,
        "ccgui-async-question-7",
        Some(&json!({ "Another question?": "Direct" })),
    )
    .unwrap_err();
    assert!(error.contains("Another question?"), "{error}");
}

#[tokio::test]
async fn route_parks_a_question_and_the_answer_frame_reads_what_it_parked() {
    let (core, registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let handled = route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "item/tool/requestUserInput",
            "params": {
                "itemId": "item-1",
                "questions": [{
                    "id": "q1",
                    "question": "Which one?",
                    "options": [{ "label": "Alpha" }],
                }],
            },
        }),
    );
    // Parked, not answered: the card waits for the user and the rpc id is
    // what the answer command writes back on.
    assert!(matches!(handled, Handled::Parked));
    let events = flushed(&core, &emitter);
    let question = events
        .iter()
        .find(|(kind, _)| kind == "question")
        .expect("the card must reach the UI");
    assert_eq!(question.1["requestId"], json!("12"));
    assert_eq!(question.1["toolUseId"], json!("item-1"));
    assert_eq!(question.1["input"]["questions"][0]["header"], json!("Q1"));
    let entry = registry.get("test-run").expect("registry entry");
    let parked = entry
        .questions
        .lock()
        .unwrap()
        .get("12")
        .cloned()
        .expect("the answer context must be parked under the rpc id");
    // The two halves of the round trip must agree: what `route` parked is
    // exactly what `answer_frame` (called by the answer command) consumes.
    let frame = answer_frame(
        parked.get("codexApp").expect("codexApp context"),
        Some(&json!({ "Which one?": "Alpha" })),
    )
    .unwrap();
    assert_eq!(frame["id"], json!(12));
    assert_eq!(
        frame["result"],
        json!({ "answers": { "q1": { "answers": ["Alpha"] } } })
    );
}

#[tokio::test]
async fn completed_agent_message_parks_async_question_even_after_text_streamed() {
    let (core, registry, emitter) = test_core();
    let mut state = TurnState::new(Some("thread_1".to_string()));
    let mut view = TurnView {
        streamed_messages: HashSet::from(["call_123".to_owned()]),
        turn_id: Some("turn_1".to_string()),
        ..TurnView::default()
    };
    let handled = route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "method": "item/completed",
            "params": {
                "threadId": "thread_1",
                "turnId": "turn_1",
                "item": {
                    "id": "call_123",
                    "type": "agentMessage",
                    "text": "Choose one.",
                    "questions": [{ "title": "Which route?", "options": ["Direct", "Queue"] }],
                },
            },
        }),
    );
    assert!(matches!(handled, Handled::Ignore));
    let events = flushed(&core, &emitter);
    let question = events
        .iter()
        .find(|(kind, _)| kind == "question")
        .expect("async questions must reach the card UI");
    assert_eq!(question.1["requestId"], json!("call_123"));
    assert_eq!(question.1["toolUseId"], json!("call_123"));
    assert_eq!(
        question.1["input"]["questions"][0]["question"],
        json!("Which route?")
    );
    assert!(
        !events.iter().any(|(kind, _)| kind == "message"),
        "the already streamed message must not be duplicated"
    );
    let entry = registry.get("test-run").expect("registry entry");
    let parked = entry
        .questions
        .lock()
        .unwrap()
        .get("call_123")
        .cloned()
        .expect("the async answer context must be parked");
    let app = parked.get("codexAppAsync").expect("async Codex context");
    assert_eq!(app["threadId"], json!("thread_1"));
    assert_eq!(app["turnId"], json!("turn_1"));
    assert_eq!(app["callId"], json!("call_123"));
    let frame = async_answer_request(
        app,
        "ccgui-async-question-8",
        Some(&json!({ "Which route?": "Queue" })),
    )
    .unwrap();
    assert_eq!(frame["method"], json!("turn/steer"));
    assert!(frame["params"]["input"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Queue"));
}

#[tokio::test]
async fn route_resolves_an_async_question_steer_reply() {
    let (core, registry, _emitter) = test_core();
    let reply = registry
        .register_pending_rpc_reply("test-run", "steer-1")
        .unwrap();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    route(
        &core,
        &mut state,
        &mut view,
        &json!({ "jsonrpc": "2.0", "id": "steer-1", "result": { "turnId": "turn_1" } }),
    );
    assert_eq!(reply.await.unwrap().unwrap()["turnId"], json!("turn_1"));
}

#[tokio::test]
async fn route_answers_an_unrenderable_question_instead_of_wedging_the_turn() {
    let (core, registry, _emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let handled = route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "item/tool/requestUserInput",
            "params": { "questions": [] },
        }),
    );
    let Handled::Answer(frame) = handled else {
        panic!("a question the card cannot show must still be answered");
    };
    assert_eq!(frame["id"], json!(8));
    assert_eq!(frame["result"], json!({ "answers": {} }));
    let entry = registry.get("test-run").expect("registry entry");
    assert!(
        entry.questions.lock().unwrap().is_empty(),
        "nothing may be left waiting for an answer"
    );
}

#[tokio::test]
async fn route_declines_an_approval_that_was_never_going_to_be_granted() {
    let (core, _registry, _emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    let handled = route(
        &core,
        &mut state,
        &mut view,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "item/commandExecution/requestApproval",
            "params": { "command": "rm -rf build" },
        }),
    );
    let Handled::Answer(frame) = handled else {
        panic!("an approval request must always be answered");
    };
    assert_eq!(frame["id"], json!(4));
    assert_eq!(frame["result"], json!({ "decision": "decline" }));
}
