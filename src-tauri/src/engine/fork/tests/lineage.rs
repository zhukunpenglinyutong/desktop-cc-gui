use super::*;

#[test]
fn deep_fork_nesting_elides_to_five_segments_behind_an_ellipsis() {
    // 深度嵌套：没有上限时一路分叉下去名字会无限长。上限是后缀链最多 5 段
    // + 整串最多 80 字符，更早的段用 `…` 表示省略。
    let (dir, db) = naming_db("ccgui-fork-name-depth");
    let mut parent = "A".to_string();
    let mut produced = Vec::new();
    for level in 0..7 {
        let title = next_fork_title(&db, "claude", &parent).unwrap();
        // 每一层都真的登记进表里：编号只看表，不插进去下一层就不是真实场景
        // （`title` 与 `custom_title` 的折法会影响同级集合）。
        insert_named_session(
            &db,
            "claude",
            &format!("00000000-0000-4000-8000-{level:012}"),
            Some(&title),
            "转录本推导标题",
        );
        produced.push(title.clone());
        parent = title;
    }

    // 第 1..5 层仍是老样子：每分叉一次加一段，不省略。
    assert_eq!(produced[0], "A (fork #1)");
    assert_eq!(
        produced[4],
        "A (fork #1) (fork #1) (fork #1) (fork #1) (fork #1)"
    );
    // 第 6 层：接上新段就是 6 段 → 只留最新 5 段，根名后插一个 `…`。
    assert_eq!(
        produced[5],
        "A … (fork #1) (fork #1) (fork #1) (fork #1) (fork #1)"
    );
    assert!(produced[5].contains(FORK_ELISION_MARK), "省略必须看得见");
    // 第 7 层：候选恰好与第 6 层同名（父名已带 `…`，`#1` 又是从完整父名算出来的
    // 起点），查重把编号顶到 `#2`。这条就是"上限压出同名"那条路。
    assert_eq!(
        produced[6],
        "A … (fork #1) (fork #1) (fork #1) (fork #1) (fork #2)"
    );
    // 每一层都不越界：段数 ≤ 5、整串 ≤ 80 字符。
    for title in &produced {
        assert!(
            title.matches(FORK_MARK).count() <= MAX_FORK_SUFFIX_SEGMENTS,
            "后缀链超过段数上限: {title}"
        );
        assert!(
            title.chars().count() <= MAX_FORK_TITLE_CHARS,
            "标题超过字符预算: {title}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_long_fork_title_truncates_the_root_and_keeps_the_suffix_chain() {
    // 字符预算：整串超过 80 时**只能**截根名——后缀链在段数上限下最多 5 段，
    // 永远放得下；`…` 与后缀链是固定尾部，不能被截掉。
    let (dir, db) = naming_db("ccgui-fork-name-budget");
    // 100 个汉字 = 300 字节：按字节截会 panic 或切出半个字，按字符截才对。
    let root = "题".repeat(100);
    let parent = format!("{root} (fork #2) (fork #3) (fork #4) (fork #5) (fork #6)");
    let title = next_fork_title(&db, "claude", &parent).unwrap();

    // 尾部 = ` …`（2）+ 5 段（`(fork #k)` 9 字符 + 分隔空格 = 每段 10）= 52，
    // 所以根名分到 80 - 52 = 28 个字符。尾部**已经**带 `…`（段数上限丢过段），
    // 根名被切也不再补第二个——一条标题里两个省略号说不清省掉的是哪一段；那 1 个
    // 字符同样不预留，所以根名照样吃满 28 个字符。
    assert_eq!(
        title.chars().count(),
        MAX_FORK_TITLE_CHARS,
        "超出预算时要把预算正好用满: {title}"
    );
    assert!(
        title.starts_with(&"题".repeat(28)),
        "根名按字符截到预算: {title}"
    );
    assert!(
        title.contains(FORK_ELISION_MARK),
        "省略标记不能被截掉: {title}"
    );
    assert_eq!(
        title.matches(FORK_ELISION_MARK).count(),
        1,
        "尾部已有 `…` 时根名不能再补一个: {title}"
    );
    assert!(
        title.ends_with("(fork #3) (fork #4) (fork #5) (fork #6) (fork #1)"),
        "整条后缀链必须原样保留（最老的 #2 是被段数上限丢掉的）: {title}"
    );
    assert!(!title.contains("(fork #2)"), "最老的段已被省略: {title}");

    // 没有后缀链时也一样：预算全给根名（80 - ` (fork #1)` 的 10 个字符 = 70），
    // 但根名被截断时最后 1 个字符必须留给 `…`——`history::truncate_chars` 是静默
    // 的，不补标记的话 `题×100` 会被截成看起来完整的 `题×70`，用户看不出被切过。
    let plain = next_fork_title(&db, "claude", &root).unwrap();
    assert_eq!(plain.chars().count(), MAX_FORK_TITLE_CHARS);
    assert_eq!(
        plain.strip_suffix(" (fork #1)"),
        Some(format!("{}…", "题".repeat(69)).as_str()),
        "单段的情况下根名分到 70 个字符，最后 1 个是省略标记: {plain}"
    );
    assert_eq!(
        plain.trim_end_matches(" (fork #1)").chars().last(),
        Some(FORK_ELISION_MARK),
        "被截断的根名必须以 `…` 收尾: {plain}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_root_cut_by_the_budget_ends_with_a_visible_ellipsis() {
    // 根名这一侧的截断也必须留痕（与 `git.rs` 截 diff 时插显式截断标记同一条
    // 约定）：`history::truncate_chars` 只做 `chars().take(max)`，不留任何提示，
    // 所以补 `…` 是这里的事——并且要从预算里**真的扣掉那 1 个字符**：只补不扣会
    // 超预算，只扣不补会让整串短 1 个字符（80 的预算只用到 79）。
    let (dir, db) = naming_db("ccgui-fork-name-root-marker");

    // 根名正好吃满预算（80 - ` (fork #1)` 的 10 个字符 = 70）：没被截，就不该
    // 凭空多出一个 `…`。
    let title = next_fork_title(&db, "claude", &"题".repeat(70)).unwrap();
    assert_eq!(title, format!("{} (fork #1)", "题".repeat(70)));
    assert!(
        !title.contains(FORK_ELISION_MARK),
        "没被截断的根名不能补省略标记: {title}"
    );

    // 只超 1 个字符也算被截：根名 69 个字符 + `…` = 预算的 70 个字符，整串正好
    // 80——预留的那 1 个字符必须真的被 `…` 用掉。
    let title = next_fork_title(&db, "claude", &"题".repeat(71)).unwrap();
    assert_eq!(
        title.chars().count(),
        MAX_FORK_TITLE_CHARS,
        "被截断时也要正好用满预算: {title}"
    );
    assert_eq!(
        title.strip_suffix(" (fork #1)"),
        Some(format!("{}…", "题".repeat(69)).as_str()),
        "被截断的根名要以 `…` 收尾: {title}"
    );

    // 尾部**已经**带 `…`（父名里带着省略标记，段数上限留下的）时：根名被截也
    // 不再补第二个，那 1 个字符同样不预留——无条件预留会得到 79 个字符
    // （80 的预算用不满）。
    let parent = format!("{} … (fork #1) (fork #3)", "题".repeat(100));
    let title = next_fork_title(&db, "claude", &parent).unwrap();
    assert_eq!(
        title.chars().count(),
        MAX_FORK_TITLE_CHARS,
        "尾部已有标记时也必须正好用满预算（预留却不插会短 1 个字符）: {title}"
    );
    assert_eq!(
        title.matches(FORK_ELISION_MARK).count(),
        1,
        "一条标题里不能出现两个省略号: {title}"
    );
    assert_eq!(
        title,
        format!("{} … (fork #1) (fork #3) (fork #1)", "题".repeat(48)),
        "尾部 32 个字符（` …` + 3 段各 10 个）扣掉后根名分到 48 个字符"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 从一个"被预算截断过的分支"再分叉，绝不会发出与父名**相同的**标题。
///
/// 这个场景值得单钉一条：`strip_elision_marker` 只能报告"这里有过一个 `…`"，分不清
/// 它是**段被省略**还是**根名被预算截断**，于是 `add_marker` 可能被压成 false、
/// 根名不再补标记，父子名塌成同一串，连 `taken_titles` 都救不了（`HashSet` 里
/// 两个相同串本来就分不开）。
///
/// 按算术不成立：子名永远比父名**多一段**后缀，根名因此少约 11 个字符，两串不可能
/// 相同。这里把两种根名长度都钉住——恰好用满预算（不截）与超出 1 个字（截出
/// `…`）——并同时走一遍 `next_fork_title` 的真实查重路径。
#[test]
fn forking_a_budget_truncated_branch_never_reuses_the_parent_title() {
    // 单段尾 ` (fork #1)` 占 10 个字符 ⇒ 根名预算 70。
    for root_len in [70usize, 71] {
        let root = "题".repeat(root_len);
        let first = capped_fork_title(&root, 1);
        let second = capped_fork_title(&first, 1);

        assert!(
            first.chars().count() <= MAX_FORK_TITLE_CHARS,
            "第一层就不该超预算（{root_len} 字根名）：{first:?}"
        );
        assert!(
            second.chars().count() <= MAX_FORK_TITLE_CHARS,
            "第二层也不该超预算（{root_len} 字根名）：{second:?}"
        );
        assert_ne!(
            first, root,
            "分支标题必须带上新段，不能等于父名（{root_len} 字根名）"
        );
        assert_ne!(
            second, first,
            "从被截断的分支再分叉，绝不能发出与父名相同的标题（{root_len} 字根名）"
        );
    }

    // 真实路径：第一层分叉的结果会立刻登记进表（写 `custom_title`），第二层分叉
    // 因此看得见它。两者必须不同名。
    let (dir, db) = naming_db("ccgui-fork-truncated-branch-chain");
    for (n, root_len) in [70usize, 71].into_iter().enumerate() {
        let root = "题".repeat(root_len);
        let a = next_fork_title(&db, "claude", &root).unwrap();
        // 每轮用不同 id：`sessions` 上 (engine, session_id) 是唯一键。
        insert_named_session(
            &db,
            "claude",
            &format!("00000000-0000-4000-8000-{n:012}"),
            Some(&a),
            "转录本推导标题",
        );
        let b = next_fork_title(&db, "claude", &a).unwrap();
        assert_ne!(
            b, a,
            "沿被截断的分支继续分叉，父子不能同名（{root_len} 字根名）"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn collapsed_fork_titles_still_get_a_free_number() {
    // 上限会把**不同**的父名压成同一个串（根名撞到同一个前缀，或后缀链被省略成
    // 同样的 5 段）。那时 `taken_titles` 的查重必须把编号顶开，否则两个会话同名、
    // 侧栏里分不清谁是谁。
    let (dir, db) = naming_db("ccgui-fork-name-collapse");

    // (1) 根名被截断后撞车：两个父名只在第 101 个字上不同，截到预算（根名 69 个
    // 字符 + `…`）之后完全一样。截断自己会留下 `…`，所以"被占住的那个候选"也是
    // 带标记的形状（不带标记的 `题×70 + " (fork #1)"` 已经不是本模块会产出的名字）。
    let root_a = format!("{}甲", "题".repeat(100));
    let root_b = format!("{}乙", "题".repeat(100));
    let collapsed = format!("{}… (fork #1)", "题".repeat(69));
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000001",
        None,
        &collapsed,
    );
    let a = next_fork_title(&db, "claude", &root_a).unwrap();
    assert_eq!(
        a,
        format!("{}… (fork #2)", "题".repeat(69)),
        "候选 #1 与已占住的名字同形，查重必须把编号顶开"
    );
    assert_ne!(a, collapsed, "被占住的候选绝不能原样发出去");

    // 两个不同的父名压成同一个根名之后必须**不同名**：真实流程里分叉结果会立刻
    // 登记进表（`register_fork_landing_with_path` 写 `custom_title`），所以第二次
    // 分叉一定看得见第一个分支已经占了那个候选串，编号要接着让开。
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000003",
        Some(&a),
        "转录本推导标题",
    );
    let b = next_fork_title(&db, "claude", &root_b).unwrap();
    assert_eq!(b, format!("{}… (fork #3)", "题".repeat(69)));
    assert_ne!(b, a, "两个父名压成同一串时，两个分支绝不能同名");

    // (2) 后缀链被省略后撞车：两个父名的新老段都不同，但接上新段后**最新的 5 段**
    // 相同（第 6 段与第 1 段都被丢掉），拼出来的候选又是同一个串。
    let parent_long = "A (fork #1) (fork #2) (fork #3) (fork #4) (fork #5) (fork #6)";
    // 被省略过的分支就是"根名带 `…` + 5 段"这个形状（上限自己产出来的样子）。
    let parent_elided = "A … (fork #9) (fork #3) (fork #4) (fork #5) (fork #6)";
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000002",
        Some("A … (fork #3) (fork #4) (fork #5) (fork #6) (fork #1)"),
        "转录本推导标题",
    );
    let c = next_fork_title(&db, "claude", parent_long).unwrap();
    let d = next_fork_title(&db, "claude", parent_elided).unwrap();
    assert_eq!(c, "A … (fork #3) (fork #4) (fork #5) (fork #6) (fork #2)");
    assert_eq!(d, c, "省略出来的同名候选同样要让开编号");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fork_sibling_numbering_uses_the_stored_ellipsis_bearing_parent() {
    // 省略标记是**存下来的父名的一部分**：同级判据必须拿完整父名去比（含 `…`），
    // 不能先"洗干净"——同一个东西两套判据必然分家。
    let (dir, db) = naming_db("ccgui-fork-name-ellipsis");
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000001",
        Some("A … (fork #1) (fork #3)"),
        "转录本推导标题",
    );
    assert_eq!(
        next_fork_title(&db, "claude", "A … (fork #1)").unwrap(),
        "A … (fork #1) (fork #4)",
        "编号必须接着完整父名下的最大同级 #3 往下走，且根名里的 `…` 保留"
    );
    // 洗干净的父名不是同一个东西：`fork_sibling_number` 只认**结尾**的段、且要求
    // 整串相等，去掉 `…` 之后那个同级就数不到了。
    assert_eq!(
        fork_sibling_number("A … (fork #1)", "A … (fork #1) (fork #3)"),
        Some(3)
    );
    assert_eq!(
        fork_sibling_number("A (fork #1)", "A … (fork #1) (fork #3)"),
        None
    );
    // 根名里带 `…`（不在结尾）也不会让拆段跑偏：只剥结尾的 `(fork #k)`。
    assert_eq!(
        split_fork_suffixes("A … B (fork #1) (fork #2)"),
        ("A … B", vec!["(fork #1)", "(fork #2)"])
    );
    // 形状不对的段留在根名里（判据只有 `fork_sibling_number` 一份，不另写一个）。
    assert_eq!(
        split_fork_suffixes("A (fork #x) (fork #1)"),
        ("A (fork #x)", vec!["(fork #1)"])
    );

    let _ = std::fs::remove_dir_all(&dir);
}
