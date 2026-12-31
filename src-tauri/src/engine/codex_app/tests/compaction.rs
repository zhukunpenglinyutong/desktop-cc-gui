use super::*;

#[tokio::test]
async fn native_compact_sends_the_thread_command_not_a_chat_message() {
    // #1623: the host's compact entry must reach the app-server as
    // `thread/compact/start`. A `turn/start` carrying "/compact" as input
    // makes the model answer a chat message and never compacts, which is
    // the reported bug.
    for tier in [None, Some("default"), Some("priority")] {
        check_compact_handshake(tier, "ok").await;
    }
    check_compact_handshake(Some("priority"), "reject-update").await;
    check_compact_handshake(Some("priority"), "reject-start").await;
    check_compact_handshake(Some("default"), "reject-start").await;
    check_compact_handshake(Some("priority"), "cancel").await;
}

async fn check_compact_handshake(tier: Option<&str>, mode: &str) {
    let peer = r#"
const assert = require('node:assert/strict');
const tier = process.argv[1];
const mode = process.argv[2];
const previous = tier === 'priority' ? null : 'priority';
let updated = false;
let pending;
const methods = ['initialize', 'config/read', 'thread/resume'];
if (tier) methods.push('thread/settings/update');
if (mode === 'cancel') methods.push('test/release', 'thread/settings/update');
else if (mode !== 'reject-update') methods.push('thread/compact/start');
if (mode === 'reject-start') methods.push('thread/settings/update');
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  assert.equal(method, methods.shift(), `unexpected method ${method}`);
  let result = method === 'config/read' ? {config:{model_provider:null}} : {};
  if (method === 'thread/resume') {
    assert.equal(params.threadId, 'thread-123');
    assert.equal(params.serviceTier, undefined);
    result = {thread: {id: 'thread-123'}, modelProvider: 'openai', model: 'test-model', serviceTier: previous};
  } else if (method === 'thread/settings/update') {
    assert.deepEqual(params, {threadId: 'thread-123', serviceTier: updated ? previous : tier});
    updated = true;
    if (mode === 'cancel' && !pending) {
      pending = id;
      return process.stderr.write('ready\n');
    }
    if (mode === 'reject-update') {
      const error = {code: -32602, message: 'tier rejected'};
      return process.stdout.write(JSON.stringify({id, error}) + '\n');
    }
  } else if (method === 'test/release') {
    return process.stdout.write(JSON.stringify({id: pending, result}) + '\n');
  } else if (method === 'thread/compact/start') {
    // The command names the thread and carries no prompt of its own.
    assert.deepEqual(params, {threadId: 'thread-123'});
    if (mode === 'reject-start') {
      const error = {code: -32600, message: 'compact rejected'};
      return process.stdout.write(JSON.stringify({id, error}) + '\n');
    }
  }
  process.stdout.write(JSON.stringify({jsonrpc: '2.0', id, result}) + '\n');
}).on('close', () => assert.deepEqual(methods, []));
"#;
    let mut command = Command::new("node");
    if mode == "cancel" {
        command.stderr(Stdio::piped());
    }
    let mut child = command
        .args(["-e", peer, tier.unwrap_or_default(), mode])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("protocol test requires the project's Node runtime");
    let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
    let killed = Arc::new(AtomicBool::new(false));
    let cancel = child.stderr.take().map(|mut ready| {
        let killed = killed.clone();
        let stdin = stdin.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut signal = [0; 6];
            ready.read_exact(&mut signal).await.unwrap();
            assert_eq!(&signal, b"ready\n");
            killed.store(true, Ordering::SeqCst);
            stdin
                .lock()
                .await
                .as_mut()
                .unwrap()
                .write_all(b"{\"method\":\"test/release\"}\n")
                .await
                .unwrap();
        })
    });
    let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
    let req = SendRequest {
        service_tier: tier.map(str::to_owned),
        ..compact_request()
    };
    let (core, _registry, _emitter) = test_core();
    let result = handshake_and_start(
        &mut server,
        &core,
        &mut TurnState::new(req.session_id.clone()),
        &mut TurnView::default(),
        &req,
        &killed,
        None,
        Some(Duration::from_secs(5)),
    )
    .await;
    drop(server);
    if let Some(cancel) = cancel {
        cancel.await.unwrap();
    }
    let status = timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("protocol peer must exit")
        .unwrap();
    assert!(status.success(), "peer rejected the compaction handshake");
    if mode != "ok" {
        let error = result.err().expect("rejection must fail compaction");
        let message = match mode {
            "reject-update" => "tier rejected",
            "cancel" => CANCELLED,
            _ => "compact rejected",
        };
        assert!(error.contains(message), "{error}");
        return;
    }
    let started = result
        .expect("compaction handshake")
        .expect("the thread must open");
    assert_eq!(started.thread_id, "thread-123");
    // The ack carries no turn id: the CLI's own summarization turn is
    // identified by its `turn/started` frame.
    assert_eq!(started.turn_id, None);
}

// The "late" peer withholds the ack until interrupt. The "early"
// peers withhold the turn id until the test has pressed Stop.
const COMPACT_PEER: &str = r#"
const assert = require('node:assert/strict');
const send = value => process.stdout.write(JSON.stringify(value) + '\n');
const timing = process.argv[1];
const threadId = 'thread-123';
const turnId = 'compact-1';
let ack;
let interrupted = false;
const started = (threadId, id) => send({method: 'turn/started', params: {threadId, turn: {id}}});
require('node:readline').createInterface({input: process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  if (method === 'initialize') return send({id, result: {}});
  if (method === 'config/read') return send({id, result: {config: {model_provider: null}}});
  if (method === 'thread/resume') return send({id, result: {modelProvider: 'openai', thread: {id: threadId}}});
  if (method === 'thread/compact/start') {
    ack = {id, result: {}};
    if (timing === 'first' || timing === 'early-after-ack') send(ack);
    if (timing.startsWith('early')) {
      return send({method: 'item/started', params: {threadId, item: {type: 'contextCompaction'}}});
    }
    started('other', 'foreign');
    started(threadId, turnId);
    if (timing === 'second') send(ack);
    started('other', 'late-foreign');
    return send({method: 'item/started', params: {threadId, item: {type: 'contextCompaction'}}});
  }
  if (method === 'test/release') {
    started('other', 'foreign');
    started(threadId, ' ');
    if (timing === 'early-before-ack') send(ack);
    return started(threadId, turnId);
  }
  assert.equal(method, 'turn/interrupt');
  assert.deepEqual(params, {threadId, turnId});
  assert.equal(interrupted, false);
  interrupted = true;
  if (timing === 'late') send(ack);
  send({id, result: {}});
  send({method: 'item/completed', params: {threadId, item: {type: 'contextCompaction'}}});
  send({method: 'turn/completed', params: {threadId, turn: {id: turnId, status: 'interrupted'}}});
}).on('close', () => assert.equal(interrupted, true));
"#;
#[tokio::test]
async fn native_compact_stop_interrupts_its_own_turn_on_either_side_of_the_ack() {
    for timing in [
        "first",
        "second",
        "late",
        "early-before-ack",
        "early-after-ack",
    ] {
        let mut child = Command::new("node")
            .args(["-e", COMPACT_PEER, timing])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let mut server = AppServer::new(Arc::clone(&stdin), child.stdout.take().unwrap());
        let (core, _registry, emitter) = test_core();
        let req = compact_request();
        let killed = Arc::new(AtomicBool::new(false));
        let mut state = TurnState::new(req.session_id.clone());
        let mut view = TurnView::default();
        timeout(Duration::from_secs(5), async {
            let (result, ()) = tokio::join!(
                handshake_and_turn(
                    &mut server,
                    &core,
                    &mut state,
                    &mut view,
                    &req,
                    &killed,
                    None
                ),
                async {
                    while !flushed(&core, &emitter)
                        .iter()
                        .any(|(k, _)| k == "compaction")
                    {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    killed.store(true, Ordering::SeqCst);
                    if timing.starts_with("early") {
                        let mut pipe = stdin.lock().await;
                        let writer = pipe.as_mut().unwrap();
                        writer
                            .write_all(b"{\"method\":\"test/release\"}\n")
                            .await
                            .unwrap();
                        writer.flush().await.unwrap();
                    }
                },
            );
            result.expect("Stop should read the interrupted completion");
            drop(server);
            drop(stdin);
            assert!(child.wait().await.unwrap().success(), "{timing}");
        })
        .await
        .expect("compaction must settle");
        assert!(flushed(&core, &emitter)
            .iter()
            .any(|(k, v)| k == "compaction" && v["active"] == false));
    }
}

// Windows: tokio's child-stdout reads run on blocking threads, freezing the paused clock so the timeout never fires and the test hangs.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn native_compact_stop_without_an_id_is_bounded_and_never_guesses() {
    let mut child = Command::new("node")
        .args(["-e", "process.stdin.on('data', () => process.exit(1))"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
    let mut server = AppServer::new(stdin, child.stdout.take().unwrap());
    let mut target = TurnStarted {
        thread_id: "own".into(),
        turn_id: None,
    };
    let killed = AtomicBool::new(true);
    for (handle, limit) in [
        (None, Duration::ZERO),
        (Some(&mut target), Duration::from_millis(100)),
    ] {
        let start = Instant::now();
        let result = server
            .pump(
                "ack",
                Expect::Reply("3"),
                start + Duration::from_millis(100),
                &killed,
                handle,
                (
                    &test_core().0,
                    &mut TurnState::new(None),
                    &mut TurnView::default(),
                ),
            )
            .await;
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(start.elapsed(), limit);
    }
    let start = Instant::now();
    let result = timeout(
        INTERRUPT_SETTLE_TIMEOUT,
        server.pump(
            "turn",
            Expect::Turn,
            None,
            &killed,
            Some(&mut target),
            (
                &test_core().0,
                &mut TurnState::new(None),
                &mut TurnView::default(),
            ),
        ),
    )
    .await
    .expect("missing turn/started must not hang Stop");
    assert_eq!(result.unwrap_err(), CANCELLED);
    assert_eq!(start.elapsed(), INTERRUPT_ID_TIMEOUT);
    drop(server);
    assert!(child.wait().await.unwrap().success());
}

#[tokio::test]
async fn compaction_items_drive_the_compaction_indicator() {
    let (core, _registry, emitter) = test_core();
    let mut state = TurnState::new(None);
    let mut view = TurnView::default();
    view.thread_id = Some("t1".into());
    for (frame, active) in [("item/started", true), ("item/completed", false)] {
        route(
            &core,
            &mut state,
            &mut view,
            &json!({
                "method": frame,
                "params": {
                    "threadId": "t1",
                    "item": { "type": "contextCompaction", "id": "compact-1" },
                },
            }),
        );
        let events = flushed(&core, &emitter);
        assert!(
            events
                .iter()
                .any(|(kind, data)| kind == "compaction"
                    && data.get("active") == Some(&json!(active))),
            "{frame}: {events:?}"
        );
    }
}
