use super::*;

struct Quiet;
impl event_sink::Emit for Quiet {
    fn emit_json(&self, _: &str, _: &str) {}
}

// The CLI has exited and its final UTF-8 line is already in BufReader. Time
// processing the previous event (including host suspension) is not silence.
#[tokio::test(start_paused = true)]
async fn suspended_reader_drains_an_already_buffered_last_line_after_exit() {
    let mut child = Command::new("sh")
        .args(["-c", r#"printf 'one\n末段🐎\n'"#])
        .stdout(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut ctx = RunContext {
        core: TurnCore {
            prompt_suggestions: false,
            sink: event_sink::EventSink::new(Arc::new(Quiet)),
            registry: Arc::new(ProcessRegistry::default()),
            engine_id: "pi".into(),
            run_id: "paused-reader".into(),
            db: None,
            followup: None,
        },
        engine_impl: Box::new(crate::engine::pi_family::pi()),
        pid: child.id().unwrap(),
        preassigned_session_id: None,
        initial_model: None,
        comparison_model: None,
        initial_effort: None,
        child: Arc::new(TokioMutex::new(child)),
        killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cleanup_files: vec![],
        mcp_restore: None,
        stderr_buf: Arc::new(Mutex::new(String::new())),
        stdout_plain_buf: Arc::new(Mutex::new(String::new())),
    };
    let mut state = TurnState::new(None);
    let mut output = open_output(stdout, &ctx);
    let mut control = open_control(&ctx);
    (&mut output.exit_rx).await.unwrap();
    output.child_exited = true;
    settle::sweep_after_exit(&mut ctx);
    assert!(matches!(
        control.read(&mut ctx, &mut state, &mut output, None).await,
        ReadAction::Line(_)
    ));
    assert!(!output.pipe.reader.buffer().is_empty());
    tokio::time::advance(std::time::Duration::from_secs(3)).await;
    let ReadAction::Line(last) = control.read(&mut ctx, &mut state, &mut output, None).await else {
        panic!("buffered final line was discarded");
    };
    assert_eq!(String::from_utf8(last).unwrap().trim(), "末段🐎");
}
