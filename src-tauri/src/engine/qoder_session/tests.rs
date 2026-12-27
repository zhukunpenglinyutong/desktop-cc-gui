use super::*;

#[cfg(unix)]
fn fake_acp(script: &str) -> SpawnedAcp {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    let mut spawned = spawn_piped_acp(&mut command, "sh", &std::env::temp_dir()).unwrap();
    spawned.acp.oauth_login_timeout = Duration::from_millis(50);
    spawned
}

#[cfg(unix)]
async fn fake_prompt(spawned: &mut SpawnedAcp) -> Result<Value, String> {
    let result = timeout(
        Duration::from_secs(5),
        spawned.acp.request(
            "session/prompt",
            json!({ "sessionId": "s-1", "prompt": [] }),
            PROMPT_TIMEOUT,
            &AtomicBool::new(false),
            Some("s-1"),
            &mut |_| {},
        ),
    )
    .await;
    teardown(&mut spawned.child).await;
    result.expect("the fake CLI should finish or reach the login deadline")
}

mod handshake;
mod login;
mod protocol;
mod routing;
mod updates;
mod workspace;
