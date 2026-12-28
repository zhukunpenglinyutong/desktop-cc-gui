use super::*;

#[test]
fn fork_sibling_number_needs_an_exact_whole_name_match() {
    // 同级判据必须是"整串相等"：`<源名> (fork #k)` 才算同级，不剥任何后缀。
    assert_eq!(fork_sibling_number("数学", "数学 (fork #1)"), Some(1));
    assert_eq!(fork_sibling_number("数学", "数学 (fork #12)"), Some(12));
    // 源名自己（未生成过任何分支）不算同级。
    assert_eq!(fork_sibling_number("数学", "数学"), None);
    // 孙分支：源名 `数学` 与它**不**整串相等（多了一截 ` (fork #1)`），不是同级。
    // 前缀判据会在这里返回 Some(1)，正是要避免的错。
    assert_eq!(
        fork_sibling_number("数学", "数学 (fork #1) (fork #1)"),
        None
    );
    // 同一个源名下，父分支才是同级——新规则下它就是"源会话当前名"。
    assert_eq!(
        fork_sibling_number("数学 (fork #1)", "数学 (fork #1) (fork #1)"),
        Some(1),
        "分叉分支时，父分支才是同级"
    );
    assert_eq!(
        fork_sibling_number("数学 (fork #1)", "数学 (fork #1) (fork #12)"),
        Some(12)
    );
    // 形状不对的一律不算（用户自己起的名字不能被动）。
    assert_eq!(fork_sibling_number("数学", "数学 (fork #)"), None);
    assert_eq!(fork_sibling_number("数学", "数学 (fork #x)"), None);
    assert_eq!(fork_sibling_number("数学", "数学 (fork #+1)"), None);
    assert_eq!(fork_sibling_number("数学", "数学 (分支)"), None);
    assert_eq!(fork_sibling_number("数学", "数学 (fork #1) 续"), None);
    assert_eq!(
        fork_sibling_number("数学", "数学 (fork #1) (fork #2)"),
        None
    );
    // 名字前半段相同也不行：整串相等是硬要求。
    assert_eq!(fork_sibling_number("数学", "数学课 (fork #1)"), None);
}

#[test]
fn fork_numbers_do_not_count_grandchildren_as_siblings() {
    // ⚠️ 这条钉的是最容易写错的那一步：同级判据必须是**整串相等**。
    // 改成前缀判据（`name.starts_with("A (fork #")`）后，下面的孙分支
    // `A (fork #1) (fork #1)` 会被数成 `A` 的同级，于是 `A` 的新分支拿到
    // `A (fork #3)`——而正确答案是 #2。
    let (dir, db) = naming_db("ccgui-fork-name-trap");
    let custom = |db: &crate::db::Db, id: &str, name: &str| {
        insert_named_session(db, "claude", id, Some(name), "转录本推导标题");
    };
    custom(&db, "00000000-0000-4000-8000-000000000001", "A");
    custom(&db, "00000000-0000-4000-8000-000000000002", "A (fork #1)");
    custom(
        &db,
        "00000000-0000-4000-8000-000000000003",
        "A (fork #1) (fork #1)",
    );

    assert_eq!(
        next_fork_title(&db, "claude", "A").unwrap(),
        "A (fork #2)",
        "孙分支不是 A 的同级：前缀判据会在这里给出 #3"
    );
    // 反向也钉一遍：分叉那个分支（它的当前名就是 `A (fork #1)`）时，孙分支
    // 才是它的同级，所以下一个是 `(fork #2)`。
    assert_eq!(
        next_fork_title(&db, "claude", "A (fork #1)").unwrap(),
        "A (fork #1) (fork #2)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forking_a_branch_appends_and_keeps_the_lineage() {
    // 命名规则的核心行为：从源会话的**当前名**追加，不剥任何后缀，所以世系在名字
    // 里可见——`A (fork #1) (fork #1)`。剥掉结尾的 `(fork #N)` 会得到
    // `A (fork #2)`，世系看不见。
    let (dir, db) = naming_db("ccgui-fork-name-lineage");
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000001",
        None,
        "A",
    );
    let name = |db: &crate::db::Db, id: &str| -> String {
        db.0.lock()
            .query_row(
                "SELECT COALESCE(custom_title, title) FROM sessions
                  WHERE engine='claude' AND session_id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
    };

    // 第一次分叉：源名 `A` 下没有任何同级 → #1。
    assert_eq!(next_fork_title(&db, "claude", "A").unwrap(), "A (fork #1)");
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000002",
        Some("A (fork #1)"),
        "转录本推导标题",
    );
    // 分叉那个分支：它的当前名就是 `A (fork #1)`，追加得到 `(fork #1)`。
    assert_eq!(
        next_fork_title(
            &db,
            "claude",
            &name(&db, "00000000-0000-4000-8000-000000000002")
        )
        .unwrap(),
        "A (fork #1) (fork #1)",
        "从分支再分叉要看得见世系"
    );
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000003",
        Some("A (fork #1) (fork #1)"),
        "转录本推导标题",
    );
    // 再分叉源会话：同级仍只有 `A (fork #1)`——孙分支不是它的同级（见上一条
    // 测试），所以是 #2，不是 #3。
    assert_eq!(next_fork_title(&db, "claude", "A").unwrap(), "A (fork #2)");
    // 源会话自己的名字没被任何一次分叉改过（未改名时反复分叉仍是 1、2、…）。
    assert_eq!(name(&db, "00000000-0000-4000-8000-000000000001"), "A");
    // 反过来源名也能直接取自表里的**当前名**：`resolve_fork_plan` 就是这么取的。
    assert_eq!(
        name(&db, "00000000-0000-4000-8000-000000000002"),
        "A (fork #1)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fork_numbers_use_max_plus_one_and_never_reuse_a_gap() {
    // 同级 {#1, #3}：下一个必须是 **#4**，缺掉的 #2 不复用（产品定的规则：
    // 用户记住的编号不能被悄悄回收）。取最小空闲编号会给出 #2，是错的。
    let (dir, db) = naming_db("ccgui-fork-name-gap");
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000001",
        None,
        "A",
    );
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000002",
        Some("A (fork #1)"),
        "转录本推导标题",
    );
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000003",
        Some("A (fork #3)"),
        "转录本推导标题",
    );
    assert_eq!(
        next_fork_title(&db, "claude", "A").unwrap(),
        "A (fork #4)",
        "空出来的 #2 是故意不复用的"
    );

    // 编号跨位数也按大小比，不按字符串比：{#2, #10} 的下一个是 #11。
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000004",
        Some("B (fork #2)"),
        "转录本推导标题",
    );
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000005",
        Some("B (fork #10)"),
        "转录本推导标题",
    );
    assert_eq!(next_fork_title(&db, "claude", "B").unwrap(), "B (fork #11)");

    // 同级集合按**引擎**取：别的引擎下同名会话不参与编号。
    insert_named_session(
        &db,
        "codex",
        "00000000-0000-4000-8000-000000000006",
        Some("C (fork #7)"),
        "转录本推导标题",
    );
    assert_eq!(
        next_fork_title(&db, "claude", "C").unwrap(),
        "C (fork #1)",
        "编号只看同一引擎下的同级"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fork_title_still_skips_a_name_taken_by_a_transcript_derived_title() {
    // `max+1` 起步之后仍保留一次查重：某个会话的**推导标题**恰好等于我们要发的
    // 名字时，两个会话同名、侧栏分不清谁是谁，所以跳过它。这不是"最小空闲编号"
    // 的回归——起点永远是同级最大值 + 1。
    let (dir, db) = naming_db("ccgui-fork-name-collision");
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000001",
        None,
        "A",
    );
    insert_named_session(
        &db,
        "claude",
        "00000000-0000-4000-8000-000000000002",
        None,
        "A (fork #1)",
    );

    assert_eq!(
        next_fork_title(&db, "claude", "A").unwrap(),
        "A (fork #2)",
        "推导标题已经占住 A (fork #1) 时不能再发同一个名字"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn next_fork_title_uses_the_source_row_current_name() {
    // 命名规则的起点：源会话**当前名** = `custom_title` 非空则用它，否则用它
    // 推导的 `title`；分支标题只在这个名字后面追加。
    let source_id = "11111111-1111-4111-8111-111111111111";
    let body = [
        claude_user_line(source_id, "你好你是谁", false, "2026-10-22T11:00:00.000Z"),
        claude_assistant_line(source_id, "我是 Claude", "2026-10-22T11:00:05.000Z"),
    ]
    .join("\n")
        + "\n";
    let (dir, db, _source_path) = fork_source_fixture("claude", source_id, "C:/repo", &body);
    // 夹具给源行写的是**固定标题**（与 body 无关），而这条测试验证的正是
    // "当前名取自源行"，所以先把源行的推导标题对齐成 body 的实际首条消息，
    // 否则断言比对的是夹具的常量，而不是本测试关心的规则。
    db.0.lock()
        .execute(
            "UPDATE sessions SET title='你好你是谁' WHERE engine='claude' AND session_id=?1",
            [source_id],
        )
        .unwrap();

    // 没改过名：当前名就是推导标题。
    let plan = resolve_fork_plan(&db, "claude", source_id, None).unwrap();
    assert_eq!(plan.source_title, "你好你是谁");
    assert_eq!(
        next_fork_title(&db, "claude", &plan.source_title).unwrap(),
        "你好你是谁 (fork #1)"
    );

    // 用户改过名：当前名换成 `custom_title`，编号也跟着换到新名字下。
    db.0.lock()
        .execute(
            "UPDATE sessions SET custom_title='数学题' WHERE engine='claude' AND session_id=?1",
            [source_id],
        )
        .unwrap();
    let plan = resolve_fork_plan(&db, "claude", source_id, None).unwrap();
    assert_eq!(plan.source_title, "数学题");
    assert_eq!(
        next_fork_title(&db, "claude", &plan.source_title).unwrap(),
        "数学题 (fork #1)"
    );

    // 纯空白的 `custom_title` 不算改名（与 `taken_titles` 的折法同一条判据）。
    db.0.lock()
        .execute(
            "UPDATE sessions SET custom_title='   ' WHERE engine='claude' AND session_id=?1",
            [source_id],
        )
        .unwrap();
    let plan = resolve_fork_plan(&db, "claude", source_id, None).unwrap();
    assert_eq!(plan.source_title, "你好你是谁");

    let _ = std::fs::remove_dir_all(&dir);
}
