use super::*;
use crate::engine::codex_app::{spawn_app_server, SpawnedCodex};
use tokio::io::AsyncBufReadExt;

fn pipe_peer(script: &str, gate: Option<&std::path::Path>) -> (TurnCore, SpawnedCodex) {
    let mut command = Command::new("node");
    command.args(["-e", script]);
    if let Some(gate) = gate {
        command.arg(gate);
    }
    let peer = spawn_app_server(&mut command, &std::env::temp_dir()).unwrap();
    let registry = Arc::new(ProcessRegistry::default());
    crate::engine::reserve_chat_run(&registry, "codex", Some("thread"), "run", false, None)
        .unwrap();
    registry.set_stdin("run", peer.server.stdin.clone());
    let core = TurnCore {
        sink: EventSink::new(Arc::new(Noop)),
        registry,
        engine_id: "codex".into(),
        run_id: "run".into(),
        db: None,
        followup: None,
    };
    (core, peer)
}

fn register<'a>(core: &'a TurnCore, server: &AppServer) -> Lease<'a> {
    let req = SendRequest {
        session_id: Some("thread".into()),
        workspace: std::env::temp_dir(),
        effort: Some("persistent".into()),
        ..Default::default()
    };
    let started = TurnStarted {
        thread_id: "thread".into(),
        turn_id: Some("turn".into()),
    };
    let killed = core.registry.get("run").unwrap().killed;
    open(
        core,
        &mut TurnState::new(req.session_id.clone()),
        &req,
        &started,
        server,
        &killed,
    )
    .unwrap()
}

async fn report(server: &mut AppServer) -> Value {
    let mut line = String::new();
    let bytes = timeout(REPLY_TIMEOUT, server.stdout.read_line(&mut line))
        .await
        .expect("Node did not report its input")
        .unwrap();
    assert!(bytes > 0, "Node exited before reporting its input");
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn codex_steering_write_preserves_large_then_small_submission_order() {
    let (core, mut peer) = pipe_peer(
        r#"
const send = value => process.stdout.write(JSON.stringify(value) + '\n');
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  const {id, method, params} = JSON.parse(line);
  const text = params.input[0].text;
  send({id, method, first:text[0], size:Buffer.byteLength(text), intact:text === text[0].repeat(text.length)});
});
"#,
        None,
    );
    let _lease = register(&core, &peer.server);
    let writer = peer.server.stdin.clone();
    let guard = writer.lock().await;
    let mut large = Box::pin(send(&core.registry, request(&"A".repeat(256 * 1024))));
    let mut small = Box::pin(send(&core.registry, request("B")));
    assert!(futures_util::poll!(large.as_mut()).is_pending());
    assert!(futures_util::poll!(small.as_mut()).is_pending());
    // Other runs can allocate IDs concurrently. This is a lower bound for
    // frames that have not yet acquired this writer, never an exact ID.
    let next_unassigned = NEXT_ID.load(Ordering::Relaxed);
    drop(guard);

    // Poll the second waiter first and withhold both replies until both
    // complete input lines have reached this run's pipe.
    let receiver = async {
        let a = report(&mut peer.server).await;
        let b = report(&mut peer.server).await;
        let ordinal = |row: &Value| {
            row["id"]
                .as_str()
                .unwrap()
                .strip_prefix(PREFIX)
                .unwrap()
                .parse::<u64>()
                .unwrap()
        };
        assert!(
            ordinal(&a) >= next_unassigned,
            "ID allocated before write lock: {a}"
        );
        assert!(ordinal(&a) < ordinal(&b), "{a} {b}");
        for (row, initial, size) in [(&a, "A", 256 * 1024), (&b, "B", 1)] {
            assert_eq!(row["method"], "turn/steer");
            assert_eq!(row["first"], initial);
            assert_eq!(row["size"], size);
            assert_eq!(row["intact"], true);
        }
        for row in [b, a] {
            assert!(core.registry.resolve_pending_rpc_reply(
                "run",
                row["id"].as_str().unwrap(),
                Ok(json!({"turnId":"turn"}))
            ));
        }
    };
    let (b, a, ()) = tokio::join!(biased; small, large, receiver);
    assert_eq!((a, b), (Outcome::Accepted, Outcome::Accepted));
    drop(writer.lock().await.take());
    assert!(timeout(REPLY_TIMEOUT, peer.child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

async fn interrupt_partial_write(expire: bool) {
    let gate = std::env::temp_dir().join(format!("ccgui-steer-read-{}", uuid::Uuid::new_v4()));
    let (core, mut peer) = pipe_peer(
        r#"
const fs = require('node:fs');
const send = value => process.stdout.write(JSON.stringify(value) + '\n');
const chunks = [];
process.stdin.on('data', chunk => {
  chunks.push(chunk);
  if (chunks.length !== 1) return;
  process.stdin.pause();
  send({received:chunk.length});
  const poll = setInterval(() => {
    if (!fs.existsSync(process.argv[1])) return;
    clearInterval(poll);
    process.stdin.resume();
  }, 5);
});
process.stdin.on('end', () => {
  const raw = Buffer.concat(chunks).toString();
  const lines = raw.split('\n').slice(0, -1);
  send({approval:raw.includes('approval-after-steer'), valid:lines.every(line => {
    try { return JSON.parse(line).method === 'turn/steer'; } catch { return false; }
  })});
});
"#,
        Some(&gate),
    );
    let _lease = register(&core, &peer.server);
    let pending = |run: &str, id: &str| core.registry.register_pending_rpc_reply(run, id).unwrap();
    let mut first = pending("run", "earlier-question");
    let mut second = pending("run", "earlier-steer");
    let mut other = pending("other", "earlier-question");
    let mut write = Box::pin(send(&core.registry, request(&"A".repeat(2 * 1024 * 1024))));
    tokio::select! {
        received = report(&mut peer.server) => assert!(received["received"].as_u64().unwrap() > 0),
        status = &mut write => panic!("write settled before peer paused: {status:?}"),
    }
    assert!(
        peer.server.stdin.try_lock().is_err(),
        "expected a partial write, not a pending acknowledgement"
    );
    let reply = json!({"jsonrpc":"2.0","id":"approval-after-steer","result":{"decision":"accept"}});
    let mut approval = Box::pin(peer.server.write(&reply));
    assert!(futures_util::poll!(approval.as_mut()).is_pending());
    if expire {
        tokio::time::pause();
        tokio::time::advance(REPLY_TIMEOUT + Duration::from_millis(1)).await;
        tokio::time::resume();
        assert_eq!(
            timeout(Duration::from_secs(1), write).await.unwrap(),
            Outcome::Uncertain
        );
    } else {
        drop(write);
    }
    assert!(matches!(first.try_recv(), Ok(Err(_))));
    assert!(matches!(second.try_recv(), Ok(Err(_))));
    assert!(matches!(
        other.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    assert!(timeout(Duration::from_secs(1), approval)
        .await
        .unwrap()
        .is_err());
    assert!(peer.server.stdin.lock().await.is_none());
    assert_eq!(
        send(&core.registry, request("B")).await,
        Outcome::Unavailable
    );

    std::fs::write(&gate, b"drain").unwrap();
    let seen = report(&mut peer.server).await;
    std::fs::remove_file(&gate).unwrap();
    assert_eq!(seen["approval"], false);
    assert_eq!(seen["valid"], true);
    assert!(timeout(REPLY_TIMEOUT, peer.child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

#[tokio::test]
async fn codex_steering_write_cancellation_retires_partial_pipe() {
    interrupt_partial_write(false).await;
}

#[tokio::test]
async fn codex_steering_write_timeout_retires_partial_pipe() {
    interrupt_partial_write(true).await;
}
