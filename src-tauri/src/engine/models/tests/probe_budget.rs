use super::*;

use super::super::probe::run_probe_with_budget;

/// A grandchild that inherited stdout keeps the pipe open after the CLI
/// exits: the read must stay inside the probe budget, not hang on EOF.
#[tokio::test]
async fn probe_budget_covers_pipe_held_by_background_grandchild() {
    #[cfg(unix)]
    let (bin, args): (&str, &[&str]) = ("/bin/sh", &["-c", "sleep 30 & echo hi"]);
    #[cfg(windows)]
    let (bin, args): (&str, &[&str]) = ("cmd", &["/c", "start /b ping -n 30 127.0.0.1 & echo hi"]);
    let started = std::time::Instant::now();
    let result =
        run_probe_with_budget(bin, args, "probe", std::time::Duration::from_millis(1500)).await;
    assert!(
        matches!(result, Err(ProbeError::Timeout(_))),
        "held pipe must hit the probe budget, got {result:?}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "probe ran {:?}, past its budget",
        started.elapsed()
    );
}
