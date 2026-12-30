use super::*;

#[test]
fn uuid_shape_is_enforced() {
    assert!(is_uuid("3f7a1c2e-9b44-4d18-8a55-6c0d2e7b91af"));
    assert!(!is_uuid("fork-test-123"));
    assert!(!is_uuid(""));
    // A session *title* is free text; it must never reach argv.
    assert!(!is_uuid("我的分叉会话"));
}

#[test]
fn sha256_matches_the_frontend_implementation() {
    // 与 `src/lib/sha256.ts` 逐字节一致是硬要求：前端算的是它手里那条用户
    // 消息的摘要，后端拿它去转录本里定位。四个向量来自前端实现的输出，
    // 中文与 emoji 覆盖多字节 UTF-8 与代理对。
    assert_eq!(
        text_sha256_hex(""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        text_sha256_hex("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        text_sha256_hex("你好，你是谁"),
        "c8602108e6785150c66dea21774d99aaa0cfbce1f0b3105356a0e96e2bb4651e"
    );
    assert_eq!(
        text_sha256_hex("🀄️ fork"),
        "cc1500f9cff7d754ce685d941a75d321e9582eb7ef8cb00d5e09d3d15a3d2253"
    );
}

#[test]
fn bad_lines_are_skipped_not_fatal() {
    assert!(parse_json_line("{not json").is_none());
    assert!(parse_json_line("   ").is_none());
    assert!(parse_json_line(r#"{"type":"user"}"#).is_some());
}

/// 锚点落在**同一轮里的第二条** user 消息上时，codex 的切点必须仍在那一轮。
///
/// 与 dsh 那条同一类问题：`anchor_turn` 数的是**可见 user 消息**条数，而 codex 的
/// 轮由 `task_started` … `task_complete` 包起来，一轮里可以有多条 user 消息（用户在
/// 一轮进行中补充说明就会这样落盘）。把消息序号直接当轮号，锚点点在某轮第二条上会
/// 让切点落到**下一轮**的 `task_complete`，分支静默多带一整轮内容。
#[test]
fn codex_anchoring_the_second_user_message_of_a_turn_still_cuts_that_turn() {
    let lines = [
        r#"{"type":"session_meta","payload":{"id":"src"}}"#, // 0
        r#"{"type":"event_msg","payload":{"type":"task_started"}}"#, // 1 轮1开始
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"第一轮提问"}]}}"#, // 2
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"第一轮追问"}]}}"#, // 3 同一轮里的第二条
        r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#, // 4 轮1结束
        r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,  // 5 轮2开始
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"第二轮提问"}]}}"#, // 6
        r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#, // 7 轮2结束
    ];
    let dir = std::env::temp_dir().join(format!("ccgui-fork-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("rollout-src.jsonl");
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    let parsed =
        crate::history::parse_session_file("codex", &path, &std::collections::HashSet::new())
            .unwrap()
            .messages;

    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("第一轮追问"),
        seq_hint: Some(2),
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };
    // 轮 1 的 `task_complete` 在第 4 行（含端点）⇒ 切点 5。
    // 把消息序号当轮号会算成"轮 2"，落到第 7 行的 `task_complete` ⇒ 8（多带一轮）。
    assert_eq!(
        fork_keep_count_codex(&path, &anchor, &parsed, &std::collections::HashSet::new()),
        Some(5),
        "锚点是第 1 轮的第二条 user 消息，切点必须仍在第 1 轮末尾"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn codex_cut_lands_between_complete_turns() {
    // 一份合成的 Codex rollout：两轮，每轮 task_started … task_complete，
    // 轮内夹着非会话记录（turn_context / token_count）。
    //
    // 两条 `response_item` 必须带 `role` 与 `content`：切点先经
    // `history::user_row_lines("codex", …)` 定位锚点的**源行号**（与解析器同一条
    // 提取器 + 规范化流水线），只有 payload.type 的空壳在真实日志里不存在，
    // 也定位不到任何 user 消息。
    let lines = [
        r#"{"type":"session_meta","payload":{"id":"src"}}"#, // 0
        r#"{"type":"event_msg","payload":{"type":"task_started"}}"#, // 1 轮1开始
        r#"{"type":"turn_context","payload":{}}"#,           // 2
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"第一轮提问"}]}}"#, // 3
        r#"{"type":"event_msg","payload":{"type":"token_count"}}"#, // 4
        r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#, // 5 轮1结束
        r#"{"type":"event_msg","payload":{"type":"task_started"}}"#, // 6 轮2开始
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"第二轮提问"}]}}"#, // 7
        r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#, // 8 轮2结束
    ];
    let dir = std::env::temp_dir().join(format!("ccgui-fork-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("rollout-src.jsonl");
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();

    // 解析出的消息：两条 user 提问（第 1、2 轮）。
    let parsed = vec![
        crate::history::Message {
            seq: 1,
            role: "user".into(),
            text: "第一轮提问".into(),
            ts: None,
            path: None,
            compact_command_seq: None,
            tool_call_id: None,
            args: None,
            result: None,
            todos: None,
            usage: None,
            model: None,
            effort: None,
            duration_ms: None,
            images: Vec::new(),
        },
        crate::history::Message {
            seq: 2,
            role: "user".into(),
            text: "第二轮提问".into(),
            ts: None,
            path: None,
            compact_command_seq: None,
            tool_call_id: None,
            args: None,
            result: None,
            todos: None,
            usage: None,
            model: None,
            effort: None,
            duration_ms: None,
            images: Vec::new(),
        },
    ];

    // 锚点 = 第二轮 → 分支**包含**第二轮，切在轮2的 task_complete 之后（第 9 行，EOF）。
    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("第二轮提问"),
        seq_hint: Some(2),
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };
    assert_eq!(
        fork_keep_count_codex(&path, &anchor, &parsed, &std::collections::HashSet::new()),
        Some(usize::MAX),
        "锚点是最后一轮 ⇒ 整份搬走（与 Claude 的哨兵对齐）"
    );

    // 锚点 = 第一轮 → 包含第一轮，切在轮1的 task_complete 之后（第 6 行）。
    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("第一轮提问"),
        seq_hint: Some(1),
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };
    assert_eq!(
        fork_keep_count_codex(&path, &anchor, &parsed, &std::collections::HashSet::new()),
        Some(6)
    );

    // 文本对不上 → None（调用方据此明确报错，绝不退化成"从末尾分叉"）。
    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("不存在的提问"),
        seq_hint: None,
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };
    assert_eq!(
        fork_keep_count_codex(&path, &anchor, &parsed, &std::collections::HashSet::new()),
        None
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn codex_cut_never_lands_inside_a_turn() {
    // 只有一轮且**没有** task_complete（未完成轮）：锚点指向它时无法"包含
    // 这一轮"（它还不是完整轮），返回 None 让调用方明确报错——绝不切在轮中间。
    // 界面只在已定稿的行上给分叉入口，所以正常操作不会走到这里。
    let lines = [
        r#"{"type":"session_meta","payload":{"id":"src"}}"#,
        r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
        r#"{"type":"response_item","payload":{"type":"message"}}"#,
    ];
    let dir = std::env::temp_dir().join(format!("ccgui-fork-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("rollout-src.jsonl");
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    let parsed = vec![crate::history::Message {
        seq: 1,
        role: "user".into(),
        text: "唯一一轮".into(),
        ts: None,
        path: None,
        compact_command_seq: None,
        tool_call_id: None,
        args: None,
        result: None,
        todos: None,
        usage: None,
        model: None,
        effort: None,
        duration_ms: None,
        images: Vec::new(),
    }];
    let anchor = ForkAnchor {
        user_text_sha256: text_sha256_hex("唯一一轮"),
        seq_hint: Some(1),
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };
    assert_eq!(
        fork_keep_count_codex(&path, &anchor, &parsed, &std::collections::HashSet::new()),
        None
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn anchor_locating_survives_extreme_seq_hints() {
    // `seq_hint` 由前端给、Web bridge 也能送到，取值不受约束。
    // `(parsed[i].seq - hint).abs()` 在 `i64::MIN` / `i64::MAX` 上会溢出
    // ——dev/test 直接 panic，release 回绕后选到错误的重复轮次。
    let text = "重复提问";
    let parsed = vec![
        user_message(1, text),
        user_message(3, text),
        user_message(5, text),
    ];
    let anchor = |hint: Option<i64>| ForkAnchor {
        user_text_sha256: text_sha256_hex(text),
        seq_hint: hint,
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };

    // 极值不 panic，且按真实距离选：最近的那条。
    assert_eq!(anchor_hit_index(&parsed, &anchor(Some(i64::MIN))), Some(0));
    assert_eq!(anchor_hit_index(&parsed, &anchor(Some(i64::MAX))), Some(2));
    // 等距（1 与 3 到 2 都是 1）：取更早的那条，切点因此稳定可复现。
    assert_eq!(anchor_hit_index(&parsed, &anchor(Some(2))), Some(0));
    // 没有提示：取最后一条（最近的一轮）。
    assert_eq!(anchor_hit_index(&parsed, &anchor(None)), Some(2));
    // 摘要大小写不敏感：形状检查本来就收大写十六进制。
    let upper = ForkAnchor {
        user_text_sha256: text_sha256_hex(text).to_ascii_uppercase(),
        seq_hint: Some(3),
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };
    assert_eq!(anchor_hit_index(&parsed, &upper), Some(1));
    // 文本对不上：None（调用方据此明确报错，绝不退化成"从末尾分叉"）。
    let missing = ForkAnchor {
        user_text_sha256: text_sha256_hex("转录本里没有这句话"),
        seq_hint: Some(i64::MIN),
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };
    assert_eq!(anchor_hit_index(&parsed, &missing), None);
}

#[test]
fn seq_hint_drift_is_what_decides_whether_the_earlier_duplicate_wins() {
    // 特性化用例：钉住 `seq_hint` 就近消歧的**几何关系**——说明评审担心的"切到上一轮"
    // 到底在什么条件下发生，也说明为什么它既不能排除、又不该盲改。
    //
    // 前后端的 seq 只在加载历史那一刻同源（历史带的是后端 seq），之后前端按
    // `lastSeq + 1 + i` 本地累加：计划审批 / 问答卡片是前端独有的消息，占一个 seq
    // 而解析器不产出它。设两次相同文本在后端的 seq 是 P1 < P2，前端点了第二次时
    // 传上来的 hint = P2 + drift：
    //   - drift >= 0（前端偏大）：到 P2 的距离是 drift，到 P1 是 (P2-P1)+drift，永远选对；
    //   - drift < 0 （前端偏小）：`hint = P2 - |drift|`，只有 2·|drift| ≥ P2-P1 才选错（等号也翻）。
    // 结论：**间隔越小、|漂移| 越大越容易切早**。相邻两轮"继续"（间隔 2）配上 1 条负向
    // 漂移就已经到中点、按「等距取更早」翻转。
    //
    // ⚠️ 上面只说了「点较晚那条」这一侧。**另一侧同样能切错**：点较早那条时前端偏大
    // 会把 hint 推过中点，于是选中较晚那条，分支**多带**用户没点的那一轮（见下面第二组）。
    // 两侧对称，所以不能把「偏大」当成安全方向。
    //
    // 真机是否真有漂移由 `log_anchor_drift`（每叉一行日志）给证据；拿到数据前不改
    // 消歧算法（不然是拿一个看不见的量换另一个看不见的量）。这条用例是那份数据的判读尺。
    let text = "继续";
    let parsed = vec![user_message(10, text), user_message(30, text)];
    let anchor = |hint: i64| ForkAnchor {
        user_text_sha256: text_sha256_hex(text),
        seq_hint: Some(hint),
        tail_occurrence: None,
        rewind_before: None,
        source_revision: None,
    };

    // —— 点较晚那条（P2=30）——
    // 前端偏大 +10（hint=40）：到 P2 更近 → 选对。
    assert_eq!(anchor_hit_index(&parsed, &anchor(40)), Some(1));
    // 前端偏小 -10（hint=20）：与 P1 等距 → 取更早那条 → 切早一轮（少了用户点的那轮）。
    assert_eq!(anchor_hit_index(&parsed, &anchor(20)), Some(0));
    // 同样的负漂移，但两次间隔够大（P1=1，P2=30，hint=20）：仍选对。
    let wide = vec![user_message(1, text), user_message(30, text)];
    assert_eq!(anchor_hit_index(&wide, &anchor(20)), Some(1));

    // —— 点较早那条（P1=10）：前端偏大正好把它推过中点 ——
    // 相邻两轮 + 前端多算 2：hint=12 距 P1 有 2、距 P2=12 是 0 → 选中较晚那条，
    // 分支**多带**一轮；此时日志打印 drift=0，最容易被读成"没有漂移、安全"。
    let adjacent = vec![user_message(10, text), user_message(12, text)];
    assert_eq!(anchor_hit_index(&adjacent, &anchor(12)), Some(1));
}

#[test]
fn tail_occurrence_pins_the_exact_duplicate_regardless_of_seq_drift() {
    // 真机复现的 bug：连发三次「继续」，点**中间**那条分叉，结果分支包含全部三轮
    // （被判定成最后一条）。根因是 `seq_hint` 与后端 seq 不同源：前端会把计划/问答
    // 卡片当成本地消息占一个 seq，漂移一两个单位就足以让"中间那条"离后一条更近。
    //
    // `tail_occurrence` 只数"这条之后还有几条同文本"，与编号无关，所以不受漂移影响。
    let text = "继续";
    let parsed = vec![
        user_message(10, text),
        user_message(14, text),
        user_message(18, text),
    ];
    let anchor = |tail: Option<u32>, hint: Option<i64>| ForkAnchor {
        user_text_sha256: text_sha256_hex(text),
        seq_hint: hint,
        tail_occurrence: tail,
        rewind_before: None,
        source_revision: None,
    };

    // 从尾部数：0=最后、1=中间、2=第一条。**即使 hint 已经被漂移推到后一条附近**，
    // tail 仍然把它定位到用户真正点击的那一条。
    assert_eq!(
        anchor_hit_index(&parsed, &anchor(Some(0), Some(18))),
        Some(2)
    );
    assert_eq!(
        anchor_hit_index(&parsed, &anchor(Some(1), Some(20))),
        Some(1)
    );
    assert_eq!(
        anchor_hit_index(&parsed, &anchor(Some(2), Some(12))),
        Some(0)
    );

    // 越界的 tail（前端窗口与转录本不一致时可能出现）退回 seq 就近，不 panic、不越界。
    assert_eq!(
        anchor_hit_index(&parsed, &anchor(Some(9), Some(18))),
        Some(2)
    );
    // 老前端不传 tail 时行为不变（就近）。
    assert_eq!(anchor_hit_index(&parsed, &anchor(None, Some(14))), Some(1));
}
