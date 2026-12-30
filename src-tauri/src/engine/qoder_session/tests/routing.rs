use super::*;

#[cfg(unix)]
use tokio::time::Instant;

/// session/prompt carries PROMPT_TIMEOUT for every ACP driver (qoder,
/// grok/kimi, minimax, omp): a prompt silent past 30 minutes must still
/// end on its own response, not "session/prompt timed out". The paused
/// clock races the read loop's idle ticks forward; the 31 minutes start
/// once the CLI has the request, because the loop's clock starts only
/// after the write.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_prompt_silent_past_thirty_minutes_runs_to_its_own_response() {
    let directory =
        std::env::temp_dir().join(format!("ccgui-acp-long-prompt-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let received = directory.join("received");
    let release = directory.join("release");
    let response = json!({ "jsonrpc": "2.0", "id": 1, "result": { "stopReason": "end_turn" } });
    let mut command = Command::new("sh");
    command.args([
            "-c",
            &format!(
                "read request; : > '{}'; while [ ! -e '{}' ]; do sleep 0.05; done; echo '{response}'; exec sleep 30",
                received.display(),
                release.display(),
            ),
        ]);
    let mut spawned = spawn_piped_acp(&mut command, "sh", &directory).unwrap();
    let killed = AtomicBool::new(false);
    let mut on_update = |_: &Value| {};
    let (result, silent_for) = tokio::join!(
        spawned.acp.request(
            "session/prompt",
            json!({ "sessionId": "s-1", "prompt": [] }),
            PROMPT_TIMEOUT,
            &killed,
            Some("s-1"),
            &mut on_update,
        ),
        async {
            while !received.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let quiet_since = Instant::now();
            tokio::time::sleep(Duration::from_secs(31 * 60)).await;
            std::fs::write(&release, b"").unwrap();
            quiet_since.elapsed()
        },
    );
    teardown(&mut spawned.child).await;
    let _ = std::fs::remove_dir_all(&directory);
    assert_eq!(result.unwrap(), json!({ "stopReason": "end_turn" }));
    assert!(silent_for >= Duration::from_secs(31 * 60), "{silent_for:?}");
}

/// Without a wall-clock cap, Stop is what ends a hung prompt: the loop
/// sends session/cancel and, when the CLI never answers, still gives up
/// after the settle window instead of waiting forever.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn stopping_a_hung_prompt_gives_up_after_the_settle_window() {
    let directory =
        std::env::temp_dir().join(format!("ccgui-acp-hung-prompt-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let received = directory.join("received");
    let mut command = Command::new("sh");
    // The shell keeps stdout open (a hung CLI, not an exited one) while
    // cat records what the driver sends.
    command.args([
        "-c",
        &format!("cat > '{}'; exec sleep 30", received.display()),
    ]);
    let mut spawned = spawn_piped_acp(&mut command, "sh", &directory).unwrap();
    let killed = AtomicBool::new(false);
    let mut on_update = |_: &Value| {};
    // A broken settle window would spin forever; the outer bound turns
    // that into a failure (it costs nothing on the paused clock).
    let (result, stopped_at) = timeout(Duration::from_secs(40 * 60), async {
        tokio::join!(
            spawned.acp.request(
                "session/prompt",
                json!({ "sessionId": "s-1", "prompt": [] }),
                PROMPT_TIMEOUT,
                &killed,
                Some("s-1"),
                &mut on_update,
            ),
            async {
                tokio::time::sleep(Duration::from_secs(31 * 60)).await;
                killed.store(true, Ordering::SeqCst);
                Instant::now()
            },
        )
    })
    .await
    .expect("Stop must end a hung prompt");
    let settled_in = stopped_at.elapsed();
    let sent = recorded(&received, "\"session/cancel\"");
    teardown(&mut spawned.child).await;
    let _ = std::fs::remove_dir_all(&directory);
    assert_eq!(result.unwrap_err(), CANCELLED);
    assert!(
        settled_in <= CANCEL_SETTLE_TIMEOUT + KILL_POLL * 2,
        "{settled_in:?}"
    );
    assert!(sent.contains("\"session/cancel\""), "{sent}");
}

/// A CLI prompt printed without a newline (qodercli's MCP OAuth
/// "[Y/n]:") glues the JSON-RPC reply onto its line; the reply must still
/// settle the request instead of being dropped until the timeout.
#[cfg(unix)]
#[tokio::test]
async fn a_reply_glued_to_a_cli_prompt_still_settles_the_request() {
    let directory =
        std::env::temp_dir().join(format!("ccgui-acp-glued-reply-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let response = json!({ "jsonrpc": "2.0", "id": 1, "result": { "ok": true } });
    let mut command = Command::new("sh");
    command.args([
            "-c",
            &format!(
                "read request; printf 'Do you want to continue? [Y/n]: '; echo '{response}'; exec sleep 30"
            ),
        ]);
    let mut spawned = spawn_piped_acp(&mut command, "sh", &directory).unwrap();
    let killed = AtomicBool::new(false);
    let result = spawned
        .acp
        .request(
            "session/new",
            json!({ "cwd": "/tmp", "mcpServers": [] }),
            Duration::from_secs(5),
            &killed,
            None,
            &mut |_| {},
        )
        .await;
    teardown(&mut spawned.child).await;
    let _ = std::fs::remove_dir_all(&directory);
    assert_eq!(result.unwrap(), json!({ "ok": true }));
}

/// Paused time races past the child process, so wait on the wall clock
/// for `cat` to record what the driver sent before tearing it down.
#[cfg(unix)]
fn recorded(path: &Path, needle: &str) -> String {
    for _ in 0..300 {
        let sent = std::fs::read_to_string(path).unwrap_or_default();
        if sent.contains(needle) {
            return sent;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::read_to_string(path).unwrap_or_default()
}

#[cfg(unix)]
#[tokio::test]
async fn interrupted_request_waiting_for_stdin_never_writes_a_late_frame() {
    let dir = std::env::temp_dir().join(format!("ccgui-acp-stop-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "cat > received"]);
    let mut spawned = spawn_piped_acp(&mut command, "sh", &dir).unwrap();
    let stdin = Arc::clone(&spawned.acp.stdin);
    let held = stdin.lock().await;
    let stopped = AtomicBool::new(false);
    let mut on_update = |_: &Value| {};
    let (result, _) = tokio::join!(
        biased;
        spawned.acp.request("session/new", json!({}), RPC_HANDSHAKE_TIMEOUT, &stopped, None, &mut on_update),
        async {
            stopped.store(true, Ordering::SeqCst);
            drop(held);
        }
    );
    stdin.lock().await.take();
    timeout(Duration::from_secs(3), spawned.child.wait())
        .await
        .unwrap()
        .unwrap();
    let received = std::fs::read(dir.join("received")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(result.unwrap_err(), CANCELLED);
    assert!(received.is_empty(), "wrote a request after cancellation");
}

#[cfg(unix)]
#[tokio::test]
async fn duplicate_response_cannot_replace_the_first_prompt_result() {
    let mut spawned = fake_acp(
        r#"
            read request
            echo '{"jsonrpc":"2.0","id":"1","result":{"stopReason":"end_turn"}}'
            echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"late failure"}}'
        "#,
    );
    assert_eq!(
        fake_prompt(&mut spawned).await.unwrap()["stopReason"],
        "end_turn"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn partial_frame_survives_poll_ticks_and_mixed_requests() {
    // Split a notification across several kill polls, interleave an unrelated
    // response and a request, then send one update after the real response.
    let mut spawned = fake_acp(
        r#"
        read request
        printf '%s' '{"jsonrpc":"2.0","method":"session/update","params":{"n":'
        sleep 0.35
        echo '1}}'
        echo '{"jsonrpc":"2.0","id":9,"result":"unrelated"}'
        echo '{"jsonrpc":"2.0","id":"agent","method":"fixture/ask","params":{}}'
        read answer
        echo '{"jsonrpc":"2.0","id":1,"result":{"reply":'"$answer"'}}'
        echo '{"jsonrpc":"2.0","method":"session/update","params":{"n":2}}'
    "#,
    );
    let mut updates = Vec::new();
    let reply = timeout(
        Duration::from_secs(5),
        spawned.acp.routed(
            "session/prompt",
            json!({}),
            PROMPT_TIMEOUT,
            &AtomicBool::new(false),
            Some("fixture"),
            &mut |frame| match frame {
                AcpLine::Notification { params, .. } => {
                    updates.push(params["n"].as_u64().unwrap());
                    None
                }
                AcpLine::AgentRequest { id, .. } => {
                    Some(jsonrpc_result_response(id, json!("answer")))
                }
                _ => None,
            },
        ),
    )
    .await;
    teardown(&mut spawned.child).await;
    let result = reply.unwrap().unwrap();
    assert_eq!(updates, [1, 2]);
    assert_eq!(result["reply"]["id"], "agent");
    assert_eq!(result["reply"]["result"], "answer");
}
