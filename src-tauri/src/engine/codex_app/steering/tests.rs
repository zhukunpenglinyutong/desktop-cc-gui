use super::super::{handshake_and_turn, pump_turn_to_end, settle, TurnView};
use super::*;
use crate::event_sink::{Emit, EventSink, PLUGIN_AGENT_EVENT_NAME};
use std::process::Stdio;
use tokio::process::{Child, Command};

mod writes;

struct Noop;
impl Emit for Noop {
    fn emit_json(&self, _: &str, _: &str) {}
}

fn request(prompt: &str) -> Request {
    serde_json::from_value(json!({
        "runId": "run", "sessionId": "thread", "turnId": "turn",
        "workspacePath": std::env::temp_dir(), "permission": "auto",
        "prompt": prompt, "imagePaths": []
    }))
    .unwrap()
}

fn chat() -> (TurnCore, SendRequest, TurnStarted, AppServer, Child) {
    chat_for(Some("thread"), "persistent")
}

fn chat_for(
    session: Option<&str>,
    reported: &str,
) -> (TurnCore, SendRequest, TurnStarted, AppServer, Child) {
    let registry = Arc::new(ProcessRegistry::default());
    crate::engine::reserve_chat_run(&registry, "codex", session, "run", false, None).unwrap();
    let core = TurnCore {
        sink: EventSink::new(Arc::new(Noop)),
        registry,
        engine_id: "codex".into(),
        run_id: "run".into(),
        db: None,
        followup: None,
    };
    let req = SendRequest {
        session_id: session.map(str::to_owned),
        workspace: std::env::temp_dir(),
        prompt: "start".into(),
        prompt_contributions: vec![],
        native_compact: false,
        images: vec![],
        model: None,
        effort: Some("persistent".into()),
        service_tier: None,
        permission: None,
        additional_dirs: vec![],
        provider_id: None,
        computer_use: None,
        memory_bot: None,
        allowed_tools: None,
        no_tools: false,
        workspace_extensions: false,
        wsl: false,
    };
    let started = TurnStarted {
        thread_id: "thread".into(),
        turn_id: Some("turn".into()),
    };
    let peer = r#"
const assert = require('node:assert/strict');
const reply = value => process.stdout.write(JSON.stringify({jsonrpc:'2.0', ...value}) + '\n');
const complete = () => reply({method:'turn/completed', params:{threadId:'thread', turn:{id:'turn', status:'completed'}}});
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  if (method === 'initialize') return reply({id, result:{}});
  if (method === 'thread/start') {
    return reply({id, result:{thread:{id:'thread'}, reasoningEffort:process.argv[1]}});
  }
  assert.equal(params.threadId, 'thread');
  if (method === 'turn/start') {
    reply({id, result:{turn:{id:'turn'}}});
    return reply({method:'item/agentMessage/delta', params:{threadId:'thread', delta:'working'}});
  }
  if (method === 'turn/interrupt') {
    assert.equal(params.turnId, 'turn');
    reply({id, result:{}});
    return complete();
  }
  assert.equal(method, 'turn/steer');
  assert.equal(params.expectedTurnId, 'turn');
  assert.equal(params.input[0].type, 'text');
  switch (params.input[0].text) {
    case 'accept': return reply({id, result:{turnId:'turn'}});
    case 'wrong': return reply({id, result:{turnId:'other'}});
    case 'missing': return reply({id, result:{}});
    case 'reject': return reply({id, error:{code:-32602, message:'rejected'}});
    case 'finish': reply({id, result:{turnId:'turn'}}); return complete();
    case 'end': return complete();
    default: assert.fail('unexpected input');
  }
});
"#;
    let mut command = Command::new("node");
    #[cfg(windows)]
    crate::engine::hide_console(&mut command);
    let mut child = command
        .args(["-e", peer, reported])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
    core.registry.set_stdin("run", stdin.clone());
    let server = AppServer::new(stdin, child.stdout.take().unwrap());
    (core, req, started, server, child)
}

#[tokio::test]
async fn handshake_steering_respects_requested_and_reported_effort() {
    struct Events(tokio::sync::mpsc::UnboundedSender<Value>);
    impl Emit for Events {
        fn emit_json(&self, _: &str, batch: &str) {
            for event in serde_json::from_str::<Vec<Value>>(batch).unwrap() {
                if event["kind"] == "codex_steer_ready" || event["kind"] == "delta" {
                    self.0.send(event).unwrap();
                }
            }
        }
    }

    for (requested, reported, desktop, enabled) in [
        ("persistent", "persistent", true, true),
        ("persistent", "persistent", false, false),
        ("high", "high", true, false),
        ("persistent", "high", true, false),
    ] {
        let (mut core, mut req, _, mut server, _child) = chat_for(None, reported);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        core.sink = EventSink::new(Arc::new(Events(tx)));
        req.effort = Some(requested.into());
        let killed = core.registry.get("run").unwrap().killed;
        let mut state = TurnState::new(None);
        let mut view = TurnView {
            desktop,
            ..TurnView::default()
        };
        let driver = handshake_and_turn(
            &mut server,
            &core,
            &mut state,
            &mut view,
            &req,
            &killed,
            None,
        );
        let client = async {
            if enabled {
                let ready = rx.recv().await.unwrap();
                assert_eq!(ready["kind"], "codex_steer_ready");
                assert_eq!(ready["runId"], "run");
                assert_eq!(ready["sessionId"], "thread");
                assert_eq!(ready["data"], "turn");
            }
            // The peer keeps the turn open after this delta until steering or Stop.
            assert_eq!(rx.recv().await.unwrap()["kind"], "delta");
            let outcome = send(&core.registry, request("finish")).await;
            if enabled {
                assert_eq!(outcome, Outcome::Accepted);
            } else {
                assert_eq!(outcome, Outcome::Unavailable);
                assert!(core.registry.kill("run"));
            }
        };
        let (result, ()) = timeout(REPLY_TIMEOUT, async { tokio::join!(driver, client) })
            .await
            .expect("Codex handshake or steering timed out");
        result.unwrap();
        core.sink.flush();
        assert!(rx.try_recv().is_err());
        assert!(core.registry.codex_turns().get("run").is_none());
    }
}

#[tokio::test]
async fn steering_checks_run_identity_and_preserves_image_input() {
    let (core, req, started, server, _child) = chat();
    let killed = core.registry.get("run").unwrap().killed;
    let mut state = TurnState::new(req.session_id.clone());
    let _lease = open(&core, &mut state, &req, &started, &server, &killed).unwrap();
    let target = core.registry.codex_turns().get("run").unwrap();
    // Steering requires the run id even when the session alias exists.
    let alias = Request {
        run_id: "thread".into(),
        ..request("accept")
    };
    assert_eq!(send(&core.registry, alias).await, Outcome::Unavailable);
    for bad in [
        Request {
            session_id: "other".into(),
            ..request("accept")
        },
        Request {
            turn_id: "old".into(),
            ..request("accept")
        },
        Request {
            permission: "bypass".into(),
            ..request("accept")
        },
        Request {
            workspace_path: req.workspace.join("other"),
            ..request("accept")
        },
    ] {
        assert_eq!(frame(&target, &bad, "id"), Err(Outcome::Unavailable));
    }
    for empty in ["", " \n\t"] {
        assert_eq!(
            send(&core.registry, request(empty)).await,
            Outcome::Rejected
        );
    }
    let mut image = request("");
    image.image_paths.push("图 1.png".into());
    let local = json!({"type":"localImage", "path":req.workspace.join("图 1.png")});
    assert_eq!(
        frame(&target, &image, "id").unwrap()["params"]["input"],
        json!([local])
    );
    image.prompt = "see\nimage".into();
    assert_eq!(
        frame(&target, &image, "id").unwrap()["params"]["input"],
        json!([{"type":"text", "text":"see\nimage"}, local])
    );
    image.image_paths.push("data:image/png;base64,AA==".into());
    assert_eq!(send(&core.registry, image).await, Outcome::Rejected);
}

#[tokio::test]
async fn only_live_persistent_chat_can_register_and_queued_writes_recheck_ownership() {
    let (mut core, req, mut started, server, _child) = chat();
    let killed = core.registry.get("run").unwrap().killed;
    let mut state = TurnState::new(req.session_id.clone());
    core.sink = EventSink::with_name(Arc::new(Noop), PLUGIN_AGENT_EVENT_NAME);
    assert!(open(&core, &mut state, &req, &started, &server, &killed).is_none());
    core.sink = EventSink::new(Arc::new(Noop));
    let register = |launch: &SendRequest, turn: &TurnStarted| {
        open(
            &core,
            &mut TurnState::new(None),
            launch,
            turn,
            &server,
            &killed,
        )
    };
    for excluded in [
        SendRequest {
            wsl: true,
            ..req.clone()
        },
        SendRequest {
            no_tools: true,
            ..req.clone()
        },
        SendRequest {
            allowed_tools: Some(vec![]),
            ..req.clone()
        },
        SendRequest {
            native_compact: true,
            ..req.clone()
        },
        SendRequest {
            computer_use: Some(true),
            ..req.clone()
        },
        SendRequest {
            effort: Some("high".into()),
            ..req.clone()
        },
    ] {
        assert!(register(&excluded, &started).is_none());
    }
    let unknown = TurnStarted {
        turn_id: None,
        ..started.clone()
    };
    assert!(register(&req, &unknown).is_none());
    assert!(core.registry.codex_turns().get("run").is_none());

    let first = register(&req, &started).unwrap();
    // Poll while the writer is locked so replacement and Stop happen before the write.
    let lock = server.stdin.lock().await;
    let mut queued = std::pin::pin!(send(&core.registry, request("accept")));
    assert!(futures_util::poll!(&mut queued).is_pending());
    started.turn_id = Some("next".into());
    let next = register(&req, &started).unwrap();
    drop(first);
    assert_eq!(
        core.registry.codex_turns().get("run").unwrap().turn_id,
        "next"
    );
    drop(lock);
    assert_eq!(queued.await, Outcome::Unavailable);

    let lock = server.stdin.lock().await;
    let current = Request {
        turn_id: "next".into(),
        ..request("accept")
    };
    let mut pending = std::pin::pin!(send(&core.registry, current));
    assert!(futures_util::poll!(&mut pending).is_pending());
    assert!(core.registry.kill("thread"));
    drop(lock);
    assert_eq!(pending.await, Outcome::Unavailable);
    drop(next);
    assert!(register(&req, &started).is_none());
    assert!(core.registry.codex_turns().get("run").is_none());
}

#[tokio::test]
async fn steering_requires_a_matching_ack_and_settles_outstanding_replies() {
    let (core, req, started, mut server, _child) = chat();
    let entry = core.registry.get("run").unwrap();
    let killed = entry.killed;
    let mut state = TurnState::new(req.session_id.clone());
    let mut view = TurnView {
        thread_id: req.session_id.clone(),
        ..Default::default()
    };
    let lease = open(&core, &mut state, &req, &started, &server, &killed).unwrap();
    let driver = async {
        pump_turn_to_end(&mut server, &core, &mut state, &mut view, &started, &killed)
            .await
            .unwrap();
        drop(lease);
        settle(
            &core,
            &mut state,
            &view,
            Ok(()),
            &killed,
            entry.pid,
            req.session_id.clone(),
        )
        .await;
    };
    let client = async {
        for (text, expected) in [
            ("accept", Outcome::Accepted),
            ("wrong", Outcome::Uncertain),
            ("missing", Outcome::Uncertain),
            ("reject", Outcome::Rejected),
            ("end", Outcome::Uncertain),
        ] {
            assert_eq!(
                send(&core.registry, request(text)).await,
                expected,
                "{text}"
            );
        }
    };
    timeout(REPLY_TIMEOUT, async { tokio::join!(driver, client) })
        .await
        .expect("the end of the turn must wake the waiting sender");
    assert!(core.registry.codex_turns().get("run").is_none());
    assert!(core.registry.get("run").is_none());
    assert!(core.registry.get("thread").is_none());
    assert_eq!(
        send(&core.registry, request("accept")).await,
        Outcome::Unavailable
    );
}
