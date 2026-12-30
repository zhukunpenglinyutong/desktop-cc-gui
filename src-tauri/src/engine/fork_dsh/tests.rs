use super::*;
use std::io::BufRead;

/// **分支写出的文件名必须被我们自己的发现逻辑认得。**
///
/// 世代号有两条独立约定：`transcript_name` 决定写什么名字，`dsh_log_generation`
/// 决定什么名字算 dsh 会话日志。两者一旦不一致，分支在磁盘上真实存在、库里有行、
/// 命令也报成功，**但扫描器永远看不见它**（`dsh_session_log()` 当成不认识的文件
/// 跳过），而按文件名解析世代的一方（host 的 resume）同样找不到 → 表现是"分支静默
/// 没有上下文"。世代 0 的裸名 `session.jsonl.zstd` 才是规范写法，写成
/// `session.v0.…` 会被判为非法（前导零）。
///
/// 所以这里断言的是**往返一致**，而不是逐字比对两个格式串——后者只能证明复制粘贴
/// 正确，证明不了两边口径相同。
#[test]
fn written_transcript_names_are_recognised_by_discovery() {
    for generation in 0u32..=12 {
        let name = transcript_name(generation);
        assert_eq!(
            crate::history::discovery::dsh_log_generation(&name),
            Some(generation),
            "自己写出的文件名必须能被自己解析回同一个世代号: {name}"
        );
    }
}

/// host 会校验「**第一帧恰好只是一行 header**」，不满足时 `session/create` 直接
/// 拒绝：
///   `corrupt Zstandard session log: first frame is not exactly one header line`
///
/// 这条测试**按帧**读回文件，而不是让解码器把所有帧拼起来读——"分成几帧"正是
/// 被校验的东西，拼起来读会把这个问题完全掩盖掉（整份日志写成一帧时，所有
/// "能读回来"的断言仍然全绿）。
#[test]
fn first_zstd_frame_is_exactly_the_header_line() {
    use std::io::Read as _;

    let (root, source, _id) = fixture(4, 4, true);
    let target = new_prefixed_uuid();
    let dest = copy_prefix(&source, &target, usize::MAX).unwrap();

    let bytes = std::fs::read(&dest).unwrap();
    // zstd 帧起始魔数 0x28 B5 2F FD：找出所有帧起点，切出第一帧。
    let magic = [0x28u8, 0xb5, 0x2f, 0xfd];
    let mut starts = Vec::new();
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4] == magic {
            starts.push(i);
            i += 4;
        } else {
            i += 1;
        }
    }
    assert!(
        starts.len() >= 2,
        "至少要两帧（header 一帧 + 其余行一帧），实际 {} 帧",
        starts.len()
    );

    let mut text = String::new();
    zstd::stream::read::Decoder::new(&bytes[starts[0]..starts[1]])
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(
        lines.len(),
        1,
        "第一帧必须**只有 header 一行**，实际 {} 行: {text:?}",
        lines.len()
    );
    assert!(
        lines[0].contains("\"type\":\"session\""),
        "第一帧必须是 dsh 的 session header: {}",
        lines[0]
    );
    assert!(
        lines[0].contains(&target),
        "header 的 id 必须是分支新 id（{target}），实际: {}",
        lines[0]
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 分支 id 的**形态**逐引擎不同，且必须与各引擎自己的规范一致。
///
/// 形态一旦分家，功能会以"看起来正常但没上下文"的方式坏掉：磁盘上（目录名 /
/// header）用的是 `session-<uuid>`，而 DB 行与传给 host 的 id 是裸 UUID 时，host 会
/// 用另一种写法另建一份投影（`inheritedEventCount: 0`、`rows` 只有新那一轮），
/// **模型读不到继承的对话**。所以把三种形态一起钉住。
#[test]
fn branch_id_shape_matches_each_engines_own_convention() {
    for engine in ["claude", "codex"] {
        let support = super::super::fork::fork_support(engine).expect("引擎必须在能力表里");
        let id = (support.target_id)();
        assert!(
            super::super::fork::is_uuid(&id),
            "{engine} 的分支 id 必须是**裸 UUID**（Claude 的 --resume 会校验文件名 stem）: {id}"
        );
    }

    let dsh = (DSH_FORK.target_id)();
    let bare = dsh.strip_prefix(DSH_SESSION_PREFIX).unwrap_or_else(|| {
        panic!("dsh 的分支 id 必须带 `{DSH_SESSION_PREFIX}` 前缀（目录名/header/host 缓存键都是这个形态）: {dsh}")
    });
    assert!(
        super::super::fork::is_uuid(bare),
        "前缀之后必须是合法 UUID: {dsh}"
    );

    // **幂等**：目录名与 header 用的就是 `branch_session_id(...)`，而分支 id 现在
    // 本身已带前缀——再补一次会得到 `session-session-<uuid>`，两边同时失效。
    assert_eq!(
        branch_session_id(&dsh),
        dsh,
        "已经带前缀的 id 不能再补一次前缀"
    );
    assert_eq!(
        branch_session_id(bare),
        dsh,
        "裸 UUID 仍应能补出规范形态（老数据/测试用）"
    );
}

/// 一段三条消息的转录本：0 号轮里夹着一条 `system-reminder`、1 号轮里夹着
/// 第二条 `user/message`（子代理回报）、2 号轮。行号固定：
/// 0 header / 1 turn1 start / 2 user / 3 assistant / 4 reminder /
/// 5 turn1 end / 6 turn2 start / 7 user / 8 子代理回报 / 9 assistant /
/// 10 turn2 end（`with_last_end = false` 时没有第 10 行）。
fn transcript(session_id: &str, cwd: &str, header_version: u32, last_end: bool) -> Vec<String> {
    let mut lines = vec![
        serde_json::json!({
            "type": "session",
            "version": header_version,
            "id": session_id,
            "createdAt": 1_791_000_000_000i64,
            "cwd": cwd,
            "isSeeded": false,
            "delegationDepth": 0,
            "agentPreset": "standard",
        })
        .to_string(),
        turn("turn/start", 1),
        user("第一轮提问"),
        assistant("第一轮回答"),
        serde_json::json!({
            "type": "user/message",
            "data": { "content": [{ "type": "text",
                "text": "<system-reminder>注入的运行时上下文</system-reminder>" }] }
        })
        .to_string(),
        turn("turn/end", 1),
        turn("turn/start", 2),
        user("第二轮提问"),
        user("子代理回报（同一轮里的第二条 user 记录）"),
        assistant("第二轮回答"),
    ];
    if last_end {
        lines.push(turn("turn/end", 2));
    }
    lines
}

fn turn(kind: &str, turn: u32) -> String {
    // `data.turn` 只是记录字段：切点不读它（见 `keep_count` 的注释）。
    serde_json::json!({ "type": kind, "data": { "turn": turn } }).to_string()
}

fn user(text: &str) -> String {
    serde_json::json!({
        "type": "user/message",
        "data": { "content": [{ "type": "text", "text": text }] }
    })
    .to_string()
}

fn assistant(text: &str) -> String {
    serde_json::json!({
        "type": "assistant/message",
        "data": { "message": { "content": [{ "type": "text", "text": text }] } }
    })
    .to_string()
}

/// 单帧 zstd（与 `scanner.rs` 测试夹具同形）。dsh 的转录本是多帧，多帧那条由
/// `multi_frame_transcripts_are_read_across_frames` 单独钉。
fn write_zstd_lines(path: &Path, lines: &[String]) {
    let file = std::fs::File::create(path).unwrap();
    let mut encoder = zstd::stream::write::Encoder::new(file, 0).unwrap();
    for line in lines {
        encoder.write_all(line.as_bytes()).unwrap();
        encoder.write_all(b"\n").unwrap();
    }
    encoder.finish().unwrap();
}

/// 每行一个独立 zstd 帧，字节直接拼接——dsh 的转录本就是这个形状。
fn write_multi_frame_lines(path: &Path, lines: &[String]) {
    let mut bytes = Vec::new();
    for line in lines {
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 0).unwrap();
        encoder.write_all(line.as_bytes()).unwrap();
        encoder.write_all(b"\n").unwrap();
        bytes.extend_from_slice(&encoder.finish().unwrap());
    }
    std::fs::write(path, bytes).unwrap();
}

/// 一个临时根目录下的源会话：`<root>/session-<uuid>/session.v<N>.jsonl.zstd`。
/// 返回 `(根目录, 源转录本路径, 源会话 id)`。
fn fixture(
    file_generation: u32,
    header_version: u32,
    last_end: bool,
) -> (PathBuf, PathBuf, String) {
    let root = std::env::temp_dir().join(format!("ccgui-fork-dsh-{}", uuid::Uuid::new_v4()));
    let session_id = branch_session_id(&uuid::Uuid::new_v4().to_string());
    let dir = root.join(&session_id);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(transcript_name(file_generation));
    let body = transcript(&session_id, "/ws", header_version, last_end);
    write_zstd_lines(&path, &body);
    (root, path, session_id)
}

fn parsed_messages(path: &Path) -> Vec<Message> {
    crate::history::parse_session_file("dsh", path, &HashSet::new())
        .unwrap()
        .messages
}

/// 解码后的每一行（分叉写出的文件必须能被同一条读取路径读回）。
fn lines_of(path: &Path) -> Vec<String> {
    crate::history::open_line_reader("dsh", path)
        .unwrap()
        .lines()
        .map(|line| line.unwrap())
        .collect()
}

fn messages_of(path: &Path) -> Vec<String> {
    parsed_messages(path)
        .iter()
        .map(|m| format!("{}:{}", m.role, m.text))
        .collect()
}

fn anchor(text: &str) -> ForkAnchor {
    ForkAnchor {
        user_text_sha256: super::super::fork::text_sha256_hex(text),
        seq_hint: None,
        tail_occurrence: None,
            rewind_before: None,
            source_revision: None,
    }
}

/// 锚点落在**同一轮里的第二条** user 消息上时，切点必须仍在那一轮。
///
/// 守的是一个真实存在过的错位：`anchor_turn` 数的是**可见 user 消息**条数，而轮界是
/// `turn/start`。夹具第 2 轮里放了两条可见 user 消息（`第二轮提问` + `子代理回报`，
/// 子代理回报就是这样落盘的）。按"第几条消息 + 1 = 第几轮"去算，锚点点在第
/// 二条上会得到**并不存在的第 3 轮**——用户点了自己看得见的消息，却收到"未能在
/// 转录本中定位该轮消息"；更糟的情形是后面还有轮，切点会**静默落到更晚的一轮**。
///
/// 所以分两步：先用 `anchor_turn` 定位是第几条可见 user 消息，再用
/// `history::user_row_lines("dsh", …)`（与解析器同一条提取器 + 规范化流水线）
/// 拿到那条消息的**源行号**，从那里往后找 `turn/end`。
#[test]
fn anchoring_the_second_user_message_of_a_turn_still_cuts_that_turn() {
    let (root, source, _id) = fixture(4, 4, true);
    let parsed = parsed_messages(&source);
    let hit = anchor("子代理回报（同一轮里的第二条 user 记录）");

    let keep = keep_count(&source, &hit, &parsed, &HashSet::new())
        .expect("锚点是第 2 轮的第二条 user 消息，必须能定位到该轮");
    // 0 header / 1 turn1 start / 2 user / 3 assistant / 4 reminder / 5 turn1 end /
    // 6 turn2 start / 7 user / 8 子代理回报 / 9 assistant / 10 turn2 end
    assert_eq!(
        keep,
        usize::MAX,
        "锚点是最后一轮 ⇒ 整份文件都搬走（哨兵，与 Claude/Codex 对齐）；文件共 11 行，等价于切在第 10 行的 turn/end 之后"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// dsh 的落盘：分支目录 + 转录本；header 的 `id` 改写、`cwd` 原样，读回来的
/// 消息与源一致。
#[test]
fn dsh_copy_prefix_rewrites_identity_and_keeps_messages() {
    let cwd = "D:\\private\\project\\desktop-cc-gui";
    let root = std::env::temp_dir().join(format!("ccgui-fork-dsh-{}", uuid::Uuid::new_v4()));
    let session_id = branch_session_id(&uuid::Uuid::new_v4().to_string());
    let dir = root.join(&session_id);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join(transcript_name(4));
    write_zstd_lines(&source, &transcript(&session_id, cwd, 4, true));

    let target = uuid::Uuid::new_v4().to_string();
    let landing = copy_prefix(&source, &target, usize::MAX).unwrap();

    // 落盘位置：同目录 + `session-<新 id>` + 源文件同一个世代名。
    assert_eq!(
        landing,
        root.join(branch_session_id(&target))
            .join("session.v4.jsonl.zstd"),
        "落盘路径必须按新 id 起名、沿用源文件的世代名"
    );
    assert_eq!(
        landing,
        derive_landing(&source, &target).unwrap(),
        "derive_landing 推出来的必须是同一条路径（登记时要用它）"
    );
    assert!(landing.is_file());
    assert_eq!(
        std::fs::read_dir(landing.parent().unwrap())
            .unwrap()
            .count(),
        1,
        "分支目录里恰好一个转录本（多一个文件就说明写歪了）"
    );

    // header：id = `session-<新 id>`（与目录名逐字相等），cwd 一字不动。
    let branch_lines = lines_of(&landing);
    let header: serde_json::Value = serde_json::from_str(&branch_lines[0]).unwrap();
    assert_eq!(header["type"], "session");
    assert_eq!(header["id"], branch_session_id(&target));
    assert_eq!(
        header["id"].as_str().unwrap(),
        landing
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap(),
        "目录名与 header 的 id 必须逐字相等（发现与读取两条路都靠它）"
    );
    assert_eq!(header["cwd"], cwd, "cwd 不参与改写（与 Codex 同一条理由）");
    assert_eq!(header["version"], 4, "世代号是转录本格式的一部分，不动");
    assert_eq!(header["agentPreset"], "standard", "其余字段一个字都不动");

    // 消息：与源逐条相同（整份文件都搬）。
    assert_eq!(messages_of(&landing), messages_of(&source));
    assert_eq!(
        messages_of(&landing),
        [
            "user:第一轮提问",
            "assistant:第一轮回答",
            "user:第二轮提问",
            "user:子代理回报（同一轮里的第二条 user 记录）",
            "assistant:第二轮回答",
        ],
        "夹具前提：system-reminder 不产出消息，同一轮的两条 user 记录都保留"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 写出去的真的是 zstd（明文 `BufReader::lines()` 读出来是二进制垃圾），
/// 而且**多帧**拼接的源能跨帧读完——dsh 的转录本就是这个形状（首帧常常只有
/// header 一行）。
#[test]
fn multi_frame_transcripts_are_read_across_frames() {
    let root = std::env::temp_dir().join(format!("ccgui-fork-dsh-{}", uuid::Uuid::new_v4()));
    let session_id = branch_session_id(&uuid::Uuid::new_v4().to_string());
    let dir = root.join(&session_id);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join(transcript_name(4));
    let body = transcript(&session_id, "/ws", 4, true);
    write_multi_frame_lines(&source, &body);

    assert_eq!(
        lines_of(&source),
        body,
        "每一行都必须读回来（只读首帧的实现会在这里只剩 header）"
    );

    let target = uuid::Uuid::new_v4().to_string();
    let landing = copy_prefix(&source, &target, usize::MAX).unwrap();
    let branch = lines_of(&landing);
    assert_eq!(branch.len(), body.len(), "条数不能少");
    assert_eq!(branch[1..], body[1..], "除 header 的 id 外逐字相同");
    assert_eq!(
        parsed_messages(&landing).len(),
        parsed_messages(&source).len(),
        "跨帧复制后再解析，消息数必须一致"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// `keep_count` 切在锚点轮的 `turn/end` 之后；一轮里有几条 `user/message`
/// 都不影响切点。
#[test]
fn dsh_cut_lands_after_the_anchor_turns_end() {
    let (root, source, _id) = fixture(4, 4, true);
    let messages = parsed_messages(&source);
    let frames = HashSet::new();

    assert_eq!(
        keep_count(&source, &anchor("第一轮提问"), &messages, &frames),
        Some(6),
        "锚点轮 = 1 号轮：切在它的 turn/end 之后（第 6 行 = 2 号轮的 turn/start）"
    );
    assert_eq!(
        keep_count(&source, &anchor("第二轮提问"), &messages, &frames),
        Some(usize::MAX),
        "锚点轮 = 2 号轮：它一轮里有两条 user 记录也不影响切点"
    );
    assert_eq!(
        keep_count(&source, &anchor("转录本里没有这句话"), &messages, &frames),
        None,
        "锚点没命中 → None（调用方明确报错，绝不退化成取到末尾）"
    );

    // 用返回值真复制一遍：分支里恰好是"1 号轮"，一条不多一条不少。
    let target = uuid::Uuid::new_v4().to_string();
    let landing = copy_prefix(&source, &target, 6).unwrap();
    assert_eq!(
        parsed_messages(&landing)
            .iter()
            .map(|m| m.text.clone())
            .collect::<Vec<_>>(),
        ["第一轮提问", "第一轮回答"],
        "切在 turn/end 之后：锚点轮留下，2 号轮的 turn/start 起一条都不能进来"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 锚点轮没有 `turn/end`（未完成轮）：`None`——绝不切在轮中间，也绝不取到末尾。
#[test]
fn dsh_cut_refuses_a_turn_without_end() {
    let (root, source, _id) = fixture(4, 4, false);
    let messages = parsed_messages(&source);
    let frames = HashSet::new();

    assert_eq!(
        keep_count(&source, &anchor("第二轮提问"), &messages, &frames),
        None,
        "未完成轮不能猜一个切点"
    );
    // 同一份文件里 1 号轮是完整的：它仍然要能切——避免把"整份文件都没有
    // turn/end"和"只有最后一轮没结束"混为一谈。
    assert_eq!(
        keep_count(&source, &anchor("第一轮提问"), &messages, &frames),
        Some(6)
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 清除本次失败的转录本及空目录，避免扫描器发现半成品。
/// 重复清理也应成功。另一个测试覆盖并发出现的无关文件。
#[test]
fn cleanup_half_written_removes_the_partial_directory() {
    let root =
        std::env::temp_dir().join(format!("ccgui-fork-dsh-cleanup-{}", uuid::Uuid::new_v4()));
    let dir = root.join(branch_session_id(&uuid::Uuid::new_v4().to_string()));
    let dest = dir.join(transcript_name(4));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&dest, b"half").unwrap();

    cleanup_half_written(&dir, &dest);
    assert!(
        !dir.exists(),
        "清理必须把半成品目录整个删掉（扫描器会把目录当成一个真会话）"
    );

    // 幂等：失败路径上目录可能压根没建起来。
    cleanup_half_written(&dir, &dest);
    assert!(!dir.exists());

    let _ = std::fs::remove_dir_all(&root);
}

/// 目标目录非空 → 明确报错，绝不覆盖、也绝不顺手删掉别人的东西。
#[test]
fn dsh_copy_prefix_never_adopts_an_occupied_directory() {
    let (root, source, _id) = fixture(4, 4, true);
    let target = uuid::Uuid::new_v4().to_string();
    let dir = root.join(branch_session_id(&target));
    std::fs::create_dir_all(&dir).unwrap();
    let foreign = dir.join("别人的东西.txt");
    std::fs::write(&foreign, "keep me").unwrap();

    let error = copy_prefix(&source, &target, usize::MAX).expect_err("目录非空时必须报错");
    assert!(error.contains("已被占用"), "{error}");
    assert_eq!(std::fs::read_to_string(&foreign).unwrap(), "keep me");

    let _ = std::fs::remove_dir_all(&root);
}

/// 空目录可以继续用（上一次失败已经清干净，只剩目录壳）：成功，且目录里
/// 恰好一个转录本。
#[test]
fn dsh_copy_prefix_reuses_an_empty_directory() {
    let (root, source, _id) = fixture(4, 4, true);
    let target = uuid::Uuid::new_v4().to_string();
    let dir = root.join(branch_session_id(&target));
    std::fs::create_dir_all(&dir).unwrap();

    let landing = copy_prefix(&source, &target, usize::MAX).unwrap();
    assert_eq!(landing.parent().unwrap(), dir);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

    let _ = std::fs::remove_dir_all(&root);
}

/// 世代号不一致时拒绝：文件名与 header 的 `version` 都是事实来源，猜错一个
/// 就会写出宿主读不了、或应用扫不到的分支。
#[test]
fn dsh_copy_prefix_refuses_a_generation_mismatch() {
    // 文件名 v3，header 说 4。
    let (root, source, _id) = fixture(3, 4, true);
    let target = uuid::Uuid::new_v4().to_string();

    let error = copy_prefix(&source, &target, usize::MAX).expect_err("世代号对不上必须报错");
    assert!(error.contains("世代号"), "{error}");
    assert!(!root.join(branch_session_id(&target)).exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn dsh_source_ids_accept_the_prefixed_and_bare_forms() {
    let uuid_text = "3f7a1c2e-9b44-4d18-8a55-6c0d2e7b91af";
    assert!(source_id_ok(uuid_text), "裸 uuid 也收");
    assert!(source_id_ok(&format!("session-{uuid_text}")));
    // 真实 id 是 `session-<uuid>`：按 UUID 判会把它们全挡在门外。
    assert!(!source_id_ok("session-"));
    assert!(!source_id_ok("session-不是uuid"));
    assert!(!source_id_ok(""));
    // 标题一类自由文本绝不能进 argv/路径。
    assert!(!source_id_ok("我的分叉会话"));
    assert!(!source_id_ok("branch-3f7a1c2e-9b44-4d18-8a55-6c0d2e7b91af"));
}

/// 能力表里的这一行必须真的指向 dsh 的实现（表是唯一白名单）。
#[test]
fn dsh_is_registered_in_the_fork_support_table() {
    let support = super::super::fork::fork_support("dsh").expect("dsh 必须在能力表里");
    assert_eq!(support.engine, "dsh");
    assert!(
        support.derive_landing.is_some(),
        "dsh 的落盘路径可推导，登记时不该让 file_path 留空"
    );
    assert!((support.source_id_ok)(
        "session-3f7a1c2e-9b44-4d18-8a55-6c0d2e7b91af"
    ));
    assert!(!(support.source_id_ok)("not-a-session"));
}

#[test]
fn cleanup_half_written_preserves_an_unrelated_sibling() {
    let dir = std::env::temp_dir().join(format!("ccgui-dsh-rollback-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let dest = dir.join(transcript_name(4));
    let sibling = dir.join("separate.json");
    std::fs::write(&dest, b"partial").unwrap();
    std::fs::write(&sibling, b"unrelated").unwrap();
    cleanup_half_written(&dir, &dest);
    assert!(!dest.exists());
    assert_eq!(std::fs::read(&sibling).unwrap(), b"unrelated");
    std::fs::remove_dir_all(dir).unwrap();
}
