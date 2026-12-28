use super::*;
use std::time::Duration;
use tokio::time::{sleep, Instant};
/// The per-run log name must sort by spawn time and stay inside the app
/// home, so the surviving file of a killed host is findable by name.
#[test]
fn host_log_path_is_stamped_under_the_app_home() {
    let home = Path::new("C:\\home\\.ccgui-next");
    let path = HostLog::path_for(home, UNIX_EPOCH + Duration::from_secs(1_791_979_847))
        .expect("a post-epoch clock names a log");
    assert_eq!(
        path,
        home.join("dsh-host-logs").join("dsh-host-1791979847.log")
    );
    assert!(HostLog::path_for(home, UNIX_EPOCH - Duration::from_secs(1)).is_none());
}

/// Lines reach the file (flushed per line: a host killed right after
/// writing must not lose its last words), and the budget rotates instead
/// of growing without bound.
#[test]
fn host_log_appends_lines_and_rotates_over_budget() {
    let home =
        std::env::temp_dir().join(format!("ccgui-next-host-log-test-{}", uuid::Uuid::new_v4()));
    // One instant for both the name and the assertion: two `now()` calls
    // can straddle a second boundary and name different files.
    let now = SystemTime::now();
    let path = HostLog::path_for(&home, now).unwrap();
    let log = HostLog::open(path.clone());
    log.line_capped("first line\n", 32);
    log.line_capped("second line\n", 32);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "first line\nsecond line\n"
    );
    // Over budget: the current file moves to `.1` and a fresh one starts.
    log.line_capped("third line that is long enough\n", 8);
    assert_eq!(
        std::fs::read_to_string(path.with_extension("log.1")).unwrap(),
        "first line\nsecond line\n"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "third line that is long enough\n"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// stdout 与 stderr 各跑一个 drain 任务（Tauri 的 tokio 是多线程 runtime，两者
/// 真并发），而超预算判断原先在锁外：两个 drain 会各自认定「该轮转」，第二次轮转
/// 把刚建好、几乎为空的文件改名覆盖 `.1`——正好毁掉这份日志唯一要留的「死前
/// 窗口」。这里由测试线程先持锁，把交错逼到近似确定：两个线程都先穿过判断、再卡在
/// 锁上（200ms 等待窗），解锁后旧实现几乎必然各轮转一次（修复后只会轮转一次）；
/// 调度极不配合时旧实现可能侥幸通过，但修复后的实现在任何调度下都通过。
#[test]
fn host_log_rotates_once_when_two_drains_hit_the_budget() {
    let home =
        std::env::temp_dir().join(format!("ccgui-next-host-log-race-{}", uuid::Uuid::new_v4()));
    let path = HostLog::path_for(&home, SystemTime::now()).unwrap();
    let log = HostLog::open(path.clone());
    // Two lines take the file over the 16-byte budget.
    log.line_capped("first line\n", 16);
    log.line_capped("second line\n", 16);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "first line\nsecond line\n"
    );

    let held = lock(&log.file);
    let entered = Arc::new(AtomicU64::new(0));
    let mut drains = Vec::new();
    for line in ["from stdout\n", "from stderr\n"] {
        let log = Arc::clone(&log);
        let entered = Arc::clone(&entered);
        drains.push(std::thread::spawn(move || {
            entered.fetch_add(1, Ordering::Relaxed);
            log.line_capped(line, 16);
        }));
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while entered.load(Ordering::Relaxed) < 2 && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    std::thread::sleep(Duration::from_millis(200)); // let both park on the lock
    drop(held);
    for drain in drains {
        drain.join().unwrap();
    }

    // The window from before the budget was hit must survive as `.1`, and
    // both drains' lines must land in the fresh file.
    assert_eq!(
        std::fs::read_to_string(path.with_extension("log.1")).unwrap(),
        "first line\nsecond line\n"
    );
    let fresh = std::fs::read_to_string(&path).unwrap();
    assert!(fresh.contains("from stdout\n"), "{fresh}");
    assert!(fresh.contains("from stderr\n"), "{fresh}");
    let _ = std::fs::remove_dir_all(&home);
}

/// 一次 spawn 一份日志、只轮转不回收：崩溃重启循环会把 dsh-host-logs 一直撑大。
/// 按文件名里的 epoch（不是 mtime）保留最近 LOG_KEEP_RUNS 份，被淘汰那份的 `.1`
/// 一起删，当前这轮与解析不出 epoch 的文件都不碰。
#[test]
fn host_log_prunes_older_runs_beyond_the_keep_count() {
    let home = std::env::temp_dir().join(format!(
        "ccgui-next-host-log-prune-{}",
        uuid::Uuid::new_v4()
    ));
    let dir = home.join(LOG_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    let epochs: Vec<u64> = (0..LOG_KEEP_RUNS as u64 + 2)
        .map(|index| 1_791_979_000 + index)
        .collect();
    for epoch in &epochs {
        std::fs::write(dir.join(run_log_name(*epoch)), "line\n").unwrap();
    }
    // Rotations: the dropped run's `.1` goes with it, a kept run's stays.
    let oldest_rotation = dir.join(format!("{}{LOG_KEEP_SUFFIX}", run_log_name(epochs[0])));
    let newest_rotation = dir.join(format!(
        "{}{LOG_KEEP_SUFFIX}",
        run_log_name(epochs[epochs.len() - 1])
    ));
    std::fs::write(&oldest_rotation, "rotated\n").unwrap();
    std::fs::write(&newest_rotation, "rotated\n").unwrap();
    let stranger = dir.join("notes.txt");
    std::fs::write(&stranger, "keep me\n").unwrap();

    let now = UNIX_EPOCH + Duration::from_secs(1_791_979_847);
    let current = HostLog::for_new_run_at(&home, now).unwrap();

    assert!(current.path.exists());
    // The two oldest runs go; the third-oldest survives with its rotation.
    assert!(!dir.join(run_log_name(epochs[0])).exists());
    assert!(!oldest_rotation.exists());
    assert!(dir.join(run_log_name(epochs[2])).exists());
    assert!(newest_rotation.exists());
    assert!(stranger.exists());
    let runs = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|entry| run_log_epoch(&entry.file_name().to_string_lossy()).is_some())
        .count();
    assert_eq!(runs, LOG_KEEP_RUNS + 1); // keep + the run we just started
    let _ = std::fs::remove_dir_all(&home);
}

/// 首次运行（日志目录还不存在）不能因为「没有目录可清理」而出错：prune 早退，
/// 建目录由 open 负责。
#[test]
fn first_run_without_a_log_directory_still_opens_the_sink() {
    let home = std::env::temp_dir().join(format!(
        "ccgui-next-host-log-first-{}",
        uuid::Uuid::new_v4()
    ));
    assert!(!home.join(LOG_DIR).exists(), "前提：目录还不存在");
    let now = SystemTime::now();
    let log = HostLog::for_new_run_at(&home, now).unwrap();
    log.line("first words\n");
    assert_eq!(std::fs::read_to_string(&log.path).unwrap(), "first words\n");
    let _ = std::fs::remove_dir_all(&home);
}

/// 启动令牌能换取 host 的 auth cookie，因此**绝不能**进磁盘日志——这条是
/// 发货不变量，不是可选优化（AGENTS.md：日志不输出凭据）。host 打印的形状
/// 是 `dsh web: http://…/?token=<URL-safe>`。
#[test]
fn host_log_redacts_the_launch_token_line() {
    let token_line = "dsh web: http://127.0.0.1:3080/?token=AbC-123_xyz\n";
    assert_eq!(
        loggable_line(token_line),
        "=== [redacted] launch token line ===\n"
    );
    // 普通行原样保留，脱敏不能顺手吃掉诊断信息。
    let plain = "ready on http://127.0.0.1:3080\n";
    assert_eq!(loggable_line(plain), plain);
    // 只是提到 token 字样（不是查询参数）不算令牌，不该被替换。
    let mentions = "GET /?notoken=1&tokenish=2\n";
    assert_eq!(loggable_line(mentions), mentions);
}

/// 真实 drain 路径的唯一端到端断言：ring 必须留下启动令牌（就绪循环要从内存
/// 里再取一次），而磁盘日志必须一个字节都拿不到它——宿主被中途杀掉时，日志
/// 是唯一幸存的产物，它得能直接交给别人看。
#[tokio::test]
async fn ring_drain_keeps_the_token_in_memory_and_out_of_the_log() {
    use tokio::io::AsyncWriteExt;

    let home = std::env::temp_dir().join(format!(
        "ccgui-next-host-log-drain-{}",
        uuid::Uuid::new_v4()
    ));
    let path = HostLog::path_for(&home, SystemTime::now()).unwrap();
    let log = HostLog::open(path.clone());
    let buf = Arc::new(Mutex::new(String::new()));

    let (mut writer, reader) = tokio::io::duplex(4096);
    spawn_ring_drain(reader, buf.clone(), None, Some(log));
    writer
        .write_all(b"dsh web: http://127.0.0.1:3080/?token=AbC-123_xyz\n")
        .await
        .unwrap();
    writer
        .write_all(b"ready on http://127.0.0.1:3080\n")
        .await
        .unwrap();
    drop(writer); // EOF ends the drain loop.

    // Wait for the drain task to see EOF and flush the second line.
    let deadline = Instant::now() + Duration::from_secs(5);
    let logged = loop {
        let logged = std::fs::read_to_string(&path).unwrap_or_default();
        if logged.contains("ready on") || Instant::now() > deadline {
            break logged;
        }
        sleep(Duration::from_millis(10)).await;
    };

    let ring = ring_snapshot(&buf);
    assert!(ring.contains("token=AbC-123_xyz"), "{ring}");
    assert!(ring.contains("ready on"), "{ring}");
    assert!(logged.contains("ready on"), "{logged}");
    assert!(logged.contains("[redacted] launch token line"), "{logged}");
    assert!(!logged.contains("AbC-123_xyz"), "{logged}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn startup_diagnostic_discards_a_token_even_when_the_ring_would_split_its_query() {
    let output = Mutex::new(String::new());
    let token_line = "dsh web: http://localhost/?token=must-never-appear\n";
    append_to_ring(&output, token_line);
    append_to_ring(
        &output,
        &format!("{}\nbind failed\n", "x".repeat(RING_CAP - 25)),
    );
    let diagnostic = startup_output(&output);
    assert!(!diagnostic.contains("never-appear"));
    assert!(diagnostic.contains("bind failed"));
    assert!(diagnostic.len() <= RING_CAP);
}
