//! respond_plan_review 的交付路径测试:批准/修改帧真实写进子进程
//! stdin、写失败退回待审、重复提交冲突。停车上下文需要 pub(crate)
//! 的 registry insert,故在 crate 内;IPC 形状与 fail-closed 见
//! tests/plan_review.rs。
use super::*;
use crate::engine::plan_review::{self, PlanDecision, PlanReview};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tauri::Manager;

pub(super) fn build_state(tag: &str) -> (tauri::App<tauri::test::MockRuntime>, Arc<crate::db::Db>) {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let dir = std::env::temp_dir().join(format!(
        "ccgui-plan-respond-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = Arc::new(crate::db::Db::open_at(&dir.join("app.db")).unwrap());
    app.manage(crate::AppState {
        db: Arc::clone(&db),
        sink: crate::event_sink::EventSink::new(Arc::new(app.handle().clone())),
        terminal_sink: crate::event_sink::EventSink::with_name(
            Arc::new(app.handle().clone()),
            crate::terminal::TERMINAL_OUTPUT_EVENT,
        ),
        plugin_sink: crate::event_sink::EventSink::with_name(
            Arc::new(app.handle().clone()),
            crate::event_sink::PLUGIN_AGENT_EVENT_NAME,
        ),
        mission_sink: crate::event_sink::EventSink::with_name(
            Arc::new(app.handle().clone()),
            crate::event_sink::MISSION_AGENT_EVENT_NAME,
        ),
        terminals: crate::terminal::TerminalRegistry::default(),
        processes: Arc::new(registry::ProcessRegistry::default()),
        emitters: crate::event_sink::BroadcastEmit::new(Arc::new(app.handle().clone())),
        web: crate::web::WebAccessState::default(),
        relay: crate::relay::RelayState::default(),
        dsh_host: Arc::new(crate::dsh_host::DshHostState::default()),
        opencode_server: Arc::new(opencode_server::OpencodeServerState::default()),
        omp_daemon: Arc::new(omp_daemon::OmpDaemonState::default()),
        worktree_creations: crate::git_worktree::CreationRegistry::default(),
    });
    (app, db)
}

fn review(plan_id: &str, session_id: &str) -> PlanReview {
    PlanReview {
        plan_id: plan_id.into(),
        engine: "dsh".into(),
        session_id: session_id.into(),
        workspace_path: "/tmp/ccgui-plan-respond-ws".into(),
        run_id: None,
        revision: 0,
        title: "Test plan".into(),
        content: "# Plan\n\ndo the thing".into(),
        content_hash: plan_review::content_hash("# Plan\n\ndo the thing"),
        complete: true,
        review_kind: plan_review::PlanReviewKind::NativeRequest,
        native_plan_id: Some(format!("native-{plan_id}")),
        exec_permission: "auto".into(),
        status: plan_review::PlanStatus::AwaitingReview,
        execution: plan_review::PlanExecution::NotStarted,
        decision: None,
        decision_intent_at: None,
        applied_at: None,
        created_at: 0,
        updated_at: 0,
        superseded_by: None,
    }
}

/// 停车一个 native_request 上下文并(可选)接一根真实 stdin。
fn park(
    app: &tauri::App<tauri::test::MockRuntime>,
    key: &str,
    plan_id: &str,
    stdin: Option<Arc<tokio::sync::Mutex<Option<tokio::process::ChildStdin>>>>,
    extra: serde_json::Value,
) {
    let state = app.state::<crate::AppState>();
    let mut parked = json!({
        "revision": 1,
        "route": "stdin",
        "frames": {
            "approve": {"jsonrpc": "2.0", "id": 9, "result": {"outcome": "approved"}},
            "changes": {"jsonrpc": "2.0", "id": 9, "result": {"outcome": "changes", "custom": PLAN_FEEDBACK_PLACEHOLDER}},
        },
    });
    if let Some(obj) = extra.as_object() {
        for (k, v) in obj {
            parked[k] = v.clone();
        }
    }
    let mut plans = std::collections::HashMap::new();
    plans.insert(plan_id.to_string(), parked);
    state.processes.insert(
        key.to_string(),
        registry::ChildEntry {
            child: None,
            pid: 4242,
            run_id: key.to_string(),
            killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reader_abort: Arc::new(std::sync::OnceLock::new()),
            stdin,
            questions: Arc::new(Mutex::new(std::collections::HashMap::new())),
            plans: Arc::new(Mutex::new(plans)),
        },
    );
}

/// 一个把 stdin 原样转到 stdout 的子进程；stdout 落进文件，返回
/// (child, stdin, 输出路径)。Unix 用 `cat`；Windows 没有 `cat`，而 `more`
/// 会分页并把制表符展开——这三个用例断言的是应用写进原生进程的帧，任何改写
/// 都会让断言失去意义，所以让 PowerShell 逐字节复制标准流。
fn frame_sink_command() -> tokio::process::Command {
    if cfg!(windows) {
        let mut command = tokio::process::Command::new("powershell");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OpenStandardInput().CopyTo([Console]::OpenStandardOutput())",
        ]);
        command
    } else {
        tokio::process::Command::new("cat")
    }
}

fn spawn_frame_sink(
    tag: &str,
) -> (
    tokio::process::Child,
    Arc<tokio::sync::Mutex<Option<tokio::process::ChildStdin>>>,
    std::path::PathBuf,
) {
    let out_path =
        std::env::temp_dir().join(format!("ccgui-plan-frames-{tag}-{}", std::process::id()));
    let out_file = std::fs::File::create(&out_path).unwrap();
    let mut child = frame_sink_command()
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::from(out_file))
        .spawn()
        .unwrap();
    let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take()));
    (child, stdin, out_path)
}

async fn drain_frames(
    app: &tauri::App<tauri::test::MockRuntime>,
    key: &str,
    mut child: tokio::process::Child,
    out_path: &std::path::Path,
) -> String {
    let entry = app.state::<crate::AppState>().processes.get(key).unwrap();
    if let Some(stdin) = entry.stdin {
        *stdin.lock().await = None;
    }
    child.wait().await.unwrap();
    std::fs::read_to_string(out_path).unwrap()
}

#[tokio::test]
async fn approve_delivers_the_native_frame_then_conflicts_on_repeat() {
    let (app, db) = build_state("approve");
    plan_review::record_review(&db, &review("plan-a", "sess-a")).unwrap();
    let (child, stdin, out_path) = spawn_frame_sink("approve");
    park(&app, "sess-a", "plan-a", Some(stdin), json!({}));

    let outcome = respond_plan_review(
        app.state::<crate::AppState>(),
        "plan-a".to_string(),
        1,
        PlanDecision::Approve,
        None,
    )
    .await
    .expect("approve must apply");
    let PlanRespondOutcome::Applied { review } = outcome else {
        panic!("approve must apply, got {outcome:?}");
    };
    assert_eq!(review.status, plan_review::PlanStatus::Approved);
    assert_eq!(review.execution, plan_review::PlanExecution::Starting);

    let written = drain_frames(&app, "sess-a", child, &out_path).await;
    assert!(written.contains("\"outcome\":\"approved\""), "{written}");

    // 停住的上下文已移除;重复提交同一 revision 返回冲突而非重复执行。
    let entry = app
        .state::<crate::AppState>()
        .processes
        .get("sess-a")
        .unwrap();
    assert!(entry.plans.lock().unwrap().is_empty());
    let again = respond_plan_review(
        app.state::<crate::AppState>(),
        "plan-a".to_string(),
        1,
        PlanDecision::Approve,
        None,
    )
    .await
    .expect("repeat respond must not error");
    assert!(
        matches!(again, PlanRespondOutcome::Conflict { .. }),
        "double submit must conflict: {again:?}"
    );
}

#[tokio::test]
async fn request_changes_substitutes_feedback_into_the_frame() {
    let (app, db) = build_state("changes");
    plan_review::record_review(&db, &review("plan-b", "sess-b")).unwrap();
    let (child, stdin, out_path) = spawn_frame_sink("changes");
    park(&app, "sess-b", "plan-b", Some(stdin), json!({}));

    let outcome = respond_plan_review(
        app.state::<crate::AppState>(),
        "plan-b".to_string(),
        1,
        PlanDecision::RequestChanges,
        Some("收紧范围,别动鉴权模块".to_string()),
    )
    .await
    .expect("changes must apply");
    let PlanRespondOutcome::Applied { review } = outcome else {
        panic!("changes must apply, got {outcome:?}");
    };
    assert_eq!(review.status, plan_review::PlanStatus::ChangesRequested);

    let written = drain_frames(&app, "sess-b", child, &out_path).await;
    assert!(written.contains("收紧范围,别动鉴权模块"), "{written}");
    assert!(!written.contains(PLAN_FEEDBACK_PLACEHOLDER), "{written}");
}

#[tokio::test]
async fn a_closed_stdin_reverts_to_pending_and_keeps_the_intent() {
    let (app, db) = build_state("revert");
    plan_review::record_review(&db, &review("plan-c", "sess-c")).unwrap();
    // stdin 已关闭:写管道失败,批准绝不显示成功。
    park(
        &app,
        "sess-c",
        "plan-c",
        Some(Arc::new(tokio::sync::Mutex::new(None))),
        json!({}),
    );

    let result = respond_plan_review(
        app.state::<crate::AppState>(),
        "plan-c".to_string(),
        1,
        PlanDecision::Approve,
        None,
    )
    .await;
    let Err(message) = result else {
        panic!("a closed stdin must fail the respond");
    };
    assert!(message.contains("NOT delivered"), "{message}");

    let reverted = plan_review::get_review(&db, "plan-c", 1).unwrap().unwrap();
    assert_eq!(reverted.status, plan_review::PlanStatus::AwaitingReview);
    assert_eq!(reverted.execution, plan_review::PlanExecution::NotStarted);
    assert!(reverted.decision_intent_at.is_some());
    assert!(reverted.applied_at.is_none());
    // 停住的上下文保留,用户可重试。
    let entry = app
        .state::<crate::AppState>()
        .processes
        .get("sess-c")
        .unwrap();
    assert!(entry.plans.lock().unwrap().contains_key("plan-c"));
}

#[tokio::test]
async fn a_changed_body_expires_the_revision_instead_of_executing() {
    let (app, db) = build_state("stale-body");
    plan_review::record_review(&db, &review("plan-d", "sess-d")).unwrap();
    let (_child, stdin, _out) = spawn_frame_sink("stale-body");
    // 停车上下文记录的正文哈希与落盘记录不一致:审批期间正文已变,
    // 先失效再要求重新审阅,绝不带着旧正文执行(PRD §4.2 末条)。
    park(
        &app,
        "sess-d",
        "plan-d",
        Some(stdin),
        json!({"contentHash": "different-hash"}),
    );

    let result = respond_plan_review(
        app.state::<crate::AppState>(),
        "plan-d".to_string(),
        1,
        PlanDecision::Approve,
        None,
    )
    .await;
    let Err(message) = result else {
        panic!("a changed body must not execute");
    };
    assert!(message.contains("expired"), "{message}");
    let expired = plan_review::get_review(&db, "plan-d", 1).unwrap().unwrap();
    assert_eq!(expired.status, plan_review::PlanStatus::Expired);
}
