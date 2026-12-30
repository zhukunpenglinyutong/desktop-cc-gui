use super::*;

#[test]
fn registration_writes_the_numbered_branch_title() {
    // 端到端跑一遍"点击即落盘"的注册链路（真 Db + 真转录本文件），断言
    // `custom_title` 真的被写成 `<源会话当前名> (fork #N)`——这一列是分支编号的
    // 唯一来源，标题没写进去，侧栏就看不出这是分支。
    let dir = std::env::temp_dir().join(format!("ccgui-fork-title-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("app.db")).unwrap();

    let src_id = "11111111-1111-4111-8111-111111111111";
    let src_path = dir.join(format!("{src_id}.jsonl"));
    let rec = |uuid: &str, parent: Option<&str>, role: &str, text: &str, ts: &str| {
        format!(
            r#"{{"type":"{role}","uuid":"{uuid}","parentUuid":{},"sessionId":"{src_id}","timestamp":"{ts}","message":{{"role":"{role}","content":[{{"type":"text","text":"{text}"}}]}}}}"#,
            match parent {
                Some(p) => format!("\"{p}\""),
                None => "null".to_string(),
            }
        )
    };
    let body = [
        rec("u1", None, "user", "你好你是谁", "2026-10-22T11:00:00.000Z"),
        rec(
            "a1",
            Some("u1"),
            "assistant",
            "我是 Claude",
            "2026-10-22T11:00:05.000Z",
        ),
    ]
    .join("\n");
    std::fs::write(&src_path, body + "\n").unwrap();
    crate::history::claude_sessions::append_title(&src_path, "源会话旧标题").unwrap();

    // 源会话行（扫描器或更早的登记留下的）
    {
        let conn = db.0.lock();
        conn.execute(
            "INSERT INTO sessions(engine, session_id, workspace_path, file_path,
                 file_size, file_mtime_ms, title, preview, message_count)
             VALUES('claude', ?1, ?2, ?3, 0, 0, '你好你是谁', '', 5)",
            rusqlite::params![src_id, dir.to_string_lossy(), src_path.to_string_lossy()],
        )
        .unwrap();
    }

    let target = "22222222-2222-4222-8222-222222222222";
    materialize_trimmed_fork(&db, "claude", src_id, target, usize::MAX).unwrap();
    let title = next_fork_title(&db, "claude", "你好你是谁").unwrap();
    assert_eq!(title, "你好你是谁 (fork #1)");
    assert!(
        register_fork_landing_with_path(
            &db,
            "claude",
            src_id,
            target,
            None,
            Some(&title),
            None,
            &mut Vec::new()
        )
        .unwrap(),
        "登记必须成功（文件已由 materialize 写好）"
    );

    let summary = crate::history::scan_summary_file(
        "claude",
        &dir.join(format!("{target}.jsonl")),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(
        summary.native_title.as_deref(),
        Some(title.as_str()),
        "重扫不得用复制来的源标题覆盖分支名"
    );

    let transcript = std::fs::read_to_string(dir.join(format!("{target}.jsonl"))).unwrap();
    let last_record: serde_json::Value =
        serde_json::from_str(transcript.lines().last().unwrap()).unwrap();
    assert_eq!(
        last_record,
        serde_json::json!({"type":"agent-name", "agentName":title, "sessionId":target})
    );

    let stored: Option<String> = {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT custom_title FROM sessions WHERE engine='claude' AND session_id=?1",
            [target],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(
        stored.as_deref(),
        Some("你好你是谁 (fork #1)"),
        "custom_title 必须被写成带编号的分支标题"
    );

    // 第二个分支要拿到 #2，不重名。
    let target2 = "33333333-3333-4333-8333-333333333333";
    materialize_trimmed_fork(&db, "claude", src_id, target2, usize::MAX).unwrap();
    let title2 = next_fork_title(&db, "claude", "你好你是谁").unwrap();
    assert_eq!(title2, "你好你是谁 (fork #2)");

    // `title` 列必须是**转录本推导**出来的标题，绝不能带 `(fork #N)`。
    // 这一列是**未改名会话的有效名**：它一旦沾上分支标题，分支自己就会被数成
    // 源会话的同级（下一个分支于是拿到 `#3` 而不是 `#2`），且要等下一次重扫把
    // `title` 覆盖掉才恢复——同一个操作因中间是否发生重扫而拿到不同编号。
    // 这里钉住"两列职责不同"。
    let derived: Option<String> = {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT title FROM sessions WHERE engine='claude' AND session_id=?1",
            [target],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(
        derived.as_deref(),
        Some("你好你是谁"),
        "title 列必须是转录本推导标题，不能写成分支标题"
    );

    // 改名只动 `custom_title`：改完之后这一行的有效名不再是 `<源名> (fork #1)`，
    // 于是它**退出同级集合**，编号空间随之收缩（`max+1` 取的是当前集合，
    // "#1 被释放"与"最大值回到 0"是同一件事）。
    {
        let conn = db.0.lock();
        conn.execute(
            "UPDATE sessions SET custom_title='改名了' WHERE engine='claude' AND session_id=?1",
            [target],
        )
        .unwrap();
    }
    assert_eq!(
        next_fork_title(&db, "claude", "你好你是谁").unwrap(),
        "你好你是谁 (fork #1)",
        "改名后释放出的编号必须立刻可复用（同级集合跟着当前名字走）"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn codex_zst_fork_limit_is_applied_to_expanded_bytes() {
    use std::io::Read;
    let (dir, db, source) = fork_source_fixture("codex", "sid", "/ws", "");
    let packed = source.with_extension("jsonl.zst");
    db.0.lock()
        .execute(
            "UPDATE sessions SET file_path=?1",
            [packed.to_string_lossy()],
        )
        .unwrap();
    for size in [MAX_FORK_SOURCE_BYTES, MAX_FORK_SOURCE_BYTES + 1] {
        let bytes = zstd::encode_all(std::io::repeat(0).take(size), 0).unwrap();
        std::fs::write(&packed, bytes).unwrap();
        let result = ensure_fork_source_within_limit(&db, "codex", "sid", false);
        assert_eq!(result.is_ok(), size <= MAX_FORK_SOURCE_BYTES);
    }
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn resolve_fork_plan_carries_the_source_workspace_and_honest_tip_flag() {
    // 都是"命令返回给前端的那份 plan"的形状。
    // 重复提问出现的两轮（0 号与 2 号）用来复核锚点定位走完整条命令路径。
    let source_id = "11111111-1111-4111-8111-111111111111";
    let workspace = "C:/repo/source-ws";
    let dup = "重复提问";
    let mid = "中间那轮";
    let body = [
        claude_user_line(source_id, dup, false, "2026-10-22T11:00:00.000Z"),
        claude_assistant_line(source_id, "A1", "2026-10-22T11:00:01.000Z"),
        claude_user_line(source_id, mid, false, "2026-10-22T11:00:02.000Z"),
        claude_assistant_line(source_id, "A2", "2026-10-22T11:00:03.000Z"),
        claude_user_line(source_id, dup, false, "2026-10-22T11:00:04.000Z"),
        claude_assistant_line(source_id, "A3", "2026-10-22T11:00:05.000Z"),
    ]
    .join("\n")
        + "\n";
    let (dir, db, _source_path) = fork_source_fixture("claude", source_id, workspace, &body);
    let anchor = |text: &str, hint: Option<i64>| ForkAnchor {
        user_text_sha256: text_sha256_hex(text),
        seq_hint: hint,
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };

    // tip 分叉：整份文件都搬，工作区必须来自**源会话行**而不是调用方当前所在
    // 的那个（前端拿它建 tab，否则分支会在另一个 cwd 里 spawn）。
    let tip = resolve_fork_plan(&db, "claude", source_id, None).unwrap();
    assert!(tip.at_tip);
    // 保留整份时**不发条数**：`usize::MAX` 过 JSON 会被 JS 读成
    // 18446744073709552000（精度已丢），一个字段同时表示"多少条"和"全部"
    // 就是陷阱。这个状态由 `at_tip` 表达，哨兵值不上线。
    assert_eq!(
        tip.keep_records, None,
        "整份保留时不能把 usize::MAX 发到线上（JS 会丢精度）"
    );
    assert_eq!(tip.workspace_path, workspace, "plan 必须带上来源工作区");
    assert_eq!(tip.source_title, "重复提问");
    assert!(is_uuid(&tip.target_session_id));

    // 单处命中：切点是它后面那一轮所在的行（user 行号表 [0,2,4,MAX]）。
    let middle = resolve_fork_plan(&db, "claude", source_id, Some(&anchor(mid, Some(2)))).unwrap();
    assert_eq!(middle.keep_records, Some(4));
    assert!(!middle.at_tip);

    // 大写摘要必须与小写等价：形状检查收大写十六进制，而 `text_sha256_hex`
    // 只产小写，不折就会以"未能在转录本中定义该轮的分叉点该轮消息"收场。
    let mut upper = anchor(mid, Some(2));
    upper.user_text_sha256 = upper.user_text_sha256.to_ascii_uppercase();
    let upper_plan = resolve_fork_plan(&db, "claude", source_id, Some(&upper)).unwrap();
    assert_eq!(upper_plan.keep_records, Some(4), "大写摘要必须命中同一轮");

    // 极端 seq_hint：不 panic，且按真实距离选中重复轮里的那一条。
    let first =
        resolve_fork_plan(&db, "claude", source_id, Some(&anchor(dup, Some(i64::MIN)))).unwrap();
    assert_eq!(
        first.keep_records,
        Some(2),
        "i64::MIN 选中最靠前的那条重复轮"
    );
    assert!(!first.at_tip);
    let last =
        resolve_fork_plan(&db, "claude", source_id, Some(&anchor(dup, Some(i64::MAX)))).unwrap();
    assert_eq!(
        last.keep_records, None,
        "i64::MAX 选中最靠后的那条重复轮（= 最后一轮 → 整份保留，哨兵值不上线）"
    );
    // 锚点正好是最后一轮时切点也是 usize::MAX（整份文件都搬了）：只看
    // `at.is_none()` 会在同一种"保留全部内容"上报 false。
    assert!(last.at_tip, "落在末尾要看实际切点，不是有没有锚点");

    // 文本对不上 → 明确报错（绝不退化成"从末尾分叉"）。
    let missing = resolve_fork_plan(
        &db,
        "claude",
        source_id,
        Some(&anchor("转录本里没有这句话", Some(i64::MIN))),
    );
    assert!(missing
        .unwrap_err()
        .contains("未能在转录本中定义该轮的分叉点"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_existing_destination_file_is_never_adopted() {
    // 目标名带的是**本次调用刚生成**的 UUIDv4，重试也只会拿到新 id
    // ——撞上同名文件说明那是别人的东西。`dest.exists() → Ok(dest)`
    // 会把一个无关转录本当成"已经落地过"，随后原样登记成分支。
    let source_id = "11111111-1111-4111-8111-111111111111";
    let body = claude_user_line(source_id, "你好", false, "2026-10-22T11:00:00.000Z") + "\n";
    let (dir, db, _source_path) = fork_source_fixture("claude", source_id, "C:/repo", &body);
    let target = "22222222-2222-4222-8222-222222222222";
    let foreign = dir.join(format!("{target}.jsonl"));
    std::fs::write(&foreign, "别人的转录本\n").unwrap();

    let error = materialize_trimmed_fork(&db, "claude", source_id, target, usize::MAX)
        .expect_err("目标文件已存在时必须报错，绝不能复用它");
    assert!(error.contains("已被占用"), "报错要说清是路径冲突: {error}");
    assert_eq!(
        std::fs::read_to_string(&foreign).unwrap(),
        "别人的转录本\n",
        "无关文件必须原样保留（不改写、不登记）"
    );
    assert_eq!(
        session_row_count(&db, "claude", target),
        0,
        "落盘失败发生在登记之前，不能留下 half-state"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn registration_is_one_transaction_and_rolls_the_file_back() {
    // INSERT 成功而 `custom_title` 的 UPDATE 失败时，只删文件不够：
    // `sessions` 行会活下来（无标题、无路径）。这里用一条只拦 UPDATE 的
    // TEMP 触发器把第二条语句打红，断言整批写入（含帧身份）一起回滚。
    let source_id = "11111111-1111-4111-8111-111111111111";
    let body = [
        claude_user_line(source_id, "你好", false, "2026-10-22T11:00:00.000Z"),
        claude_assistant_line(source_id, "在", "2026-10-22T11:00:01.000Z"),
    ]
    .join("\n")
        + "\n";
    let (dir, db, _source_path) = fork_source_fixture("claude", source_id, "C:/repo", &body);
    // 源会话有两条内部帧身份：它们也必须随同一个事务回滚。
    for hash in ["a".repeat(64), "b".repeat(64)] {
        db.record_accepted_internal_frame_hash("claude", source_id, &hash, "C:/repo")
            .unwrap();
    }
    let target = "22222222-2222-4222-8222-222222222222";
    let written = materialize_trimmed_fork(&db, "claude", source_id, target, usize::MAX).unwrap();
    {
        let conn = db.0.lock();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fork_test_block_title
               BEFORE UPDATE OF custom_title ON sessions
             BEGIN SELECT RAISE(ABORT, 'fork test: custom_title blocked'); END;",
        )
        .unwrap();
    }

    let error = register_fork_or_rollback(
        &db,
        "claude",
        source_id,
        target,
        &written,
        "标题 (fork #1)",
        None,
        &mut Vec::new(),
    )
    .expect_err("标题写不进去就是登记失败");
    assert!(
        error.contains("设置分支标题失败"),
        "报错要指向真正失败的那一步: {error}"
    );
    assert_eq!(
        session_row_count(&db, "claude", target),
        0,
        "sessions 行必须随事务回滚"
    );
    assert_eq!(
        frame_row_count(&db, "claude", target),
        0,
        "帧身份也必须一起回滚（否则留下一个没有会话的记录集）"
    );
    assert!(!written.exists(), "登记失败必须把刚写的文件删掉（§4.1）");

    // 触发器撤掉后重来一次：同一条链路必须能成功，帧身份真的整份复制过来。
    {
        let conn = db.0.lock();
        conn.execute_batch("DROP TRIGGER fork_test_block_title;")
            .unwrap();
    }
    let written = materialize_trimmed_fork(&db, "claude", source_id, target, usize::MAX).unwrap();
    register_fork_or_rollback(
        &db,
        "claude",
        source_id,
        target,
        &written,
        "标题 (fork #1)",
        None,
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(session_row_count(&db, "claude", target), 1);
    assert_eq!(
        frame_row_count(&db, "claude", target),
        2,
        "源会话的帧身份要整份复制给分支"
    );
    let title: Option<String> = {
        let conn = db.0.lock();
        conn.query_row(
            "SELECT custom_title FROM sessions WHERE engine='claude' AND session_id=?1",
            [target],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(title.as_deref(), Some("标题 (fork #1)"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_transcript_is_a_failure_not_a_silent_success() {
    // `register_fork_landing_with_path` 对"文件不在"返回 `Ok(false)`：调用方
    // 只匹配 `Err` 就会命令报成功而 `sessions` 行并不存在——分支页签
    // 打开就是 `session not found`，正是设计稿 §4.1 禁止的半状态。
    let source_id = "11111111-1111-4111-8111-111111111111";
    let body = claude_user_line(source_id, "你好", false, "2026-10-22T11:00:00.000Z") + "\n";
    let (dir, db, _source_path) = fork_source_fixture("claude", source_id, "C:/repo", &body);
    let target = "22222222-2222-4222-8222-222222222222";
    let missing = dir.join(format!("{target}.jsonl"));

    // 登记层维持自己的契约：文件不在就 `Ok(false)`，不写指向不存在文件的行。
    assert!(!register_fork_landing_with_path(
        &db,
        "claude",
        source_id,
        target,
        Some(&missing.to_string_lossy()),
        Some("标题"),
        None,
        &mut Vec::new(),
    )
    .unwrap());
    // 调用层必须把它当失败，而不是"没报错就算成功"。
    let error = register_fork_or_rollback(
        &db,
        "claude",
        source_id,
        target,
        &missing,
        "标题",
        None,
        &mut Vec::new(),
    )
    .expect_err("Ok(false) 不是成功");
    assert!(error.contains("未被登记"), "{error}");
    assert_eq!(session_row_count(&db, "claude", target), 0);

    let _ = std::fs::remove_dir_all(&dir);
}
