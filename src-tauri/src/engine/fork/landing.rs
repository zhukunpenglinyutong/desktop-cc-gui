//! 落盘与登记：写分支转录本、登记 `sessions` 行、失败回滚。

use super::*;
/// 登记分支，并把两条失败路径都收口成"连文件一起回滚"的 `Err`。
///
/// `register_fork_landing_with_path` 的 `Ok(false)`（文件不在、拒绝登记）**不是
/// 成功**：命令会返回一个看起来"已经落地"的 `ForkPlan`，而 `sessions` 行并不
/// 存在——分支页签打开就是 `session not found`，正是设计稿 §4.1 禁止的半状态。
/// 所以 `false` 与 `Err` 同等对待，都由这里删掉刚写的文件再报错。
pub(super) fn register_fork_or_rollback(
    db: &crate::db::Db,
    engine: &str,
    source_session_id: &str,
    target_session_id: &str,
    written: &Path,
    title: &str,
    degraded: &mut Vec<String>,
) -> Result<(), String> {
    let registered = register_fork_landing_with_path(
        db,
        engine,
        source_session_id,
        target_session_id,
        Some(&written.to_string_lossy()),
        Some(title),
        degraded,
    );
    match registered {
        Ok(true) => Ok(()),
        Ok(false) => {
            // 文件在写完与登记之间消失（外部删除、杀软隔离）：登记拒绝写一行指向
            // 不存在文件的记录，这里也没什么可回滚的，但绝不能报成功。
            cleanup_fork_artifact(engine, written);
            Err(format!(
                "分支转录本未被登记（文件不存在）: {}",
                written.display()
            ))
        }
        Err(error) => {
            cleanup_fork_artifact(engine, written);
            Err(error)
        }
    }
}


/// 按能力表回滚分支产物；查不到能力项时退化成"只删文件"（未知引擎本不该走到这里，
/// 但回滚路径不能因此 panic 或什么都不删）。
pub(super) fn cleanup_fork_artifact(engine: &str, written: &Path) {
    let cleanup = fork_support(engine)
        .map(|support| support.cleanup)
        .unwrap_or(remove_written_file);
    cleanup(written);
}


/// 回滚与"坏行"语义的回归用例。
#[cfg(test)]
mod artifact_tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ccgui-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// dsh 的分支产物是目录 + 里面的转录本：回滚必须把目录一起删掉，否则那个
    /// `session-<uuid>` 一直被占着（下次同 id 复用会撞上"目录已被占用"）。
    #[test]
    fn dsh_rollback_removes_the_branch_directory_too() {
        let dir = temp_dir("dsh-rollback");
        let branch = dir.join("session-3f7a1c2e-9b44-4d18-8a55-6c0d2e7b91af");
        std::fs::create_dir_all(&branch).unwrap();
        let written = branch.join("session.v4.jsonl.zstd");
        std::fs::write(&written, b"x").unwrap();

        cleanup_fork_artifact("dsh", &written);

        assert!(!written.exists(), "转录本应被删掉");
        assert!(!branch.exists(), "分支目录应被删掉");
        assert!(dir.exists(), "上层目录不是我们的，不该动");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 单文件引擎（Claude / Codex）只删文件，不碰上层目录——那是引擎的会话目录，
    /// 里面还有别的会话。
    #[test]
    fn rollback_for_file_only_engines_keeps_the_engine_directory() {
        let dir = temp_dir("claude-rollback");
        let written = dir.join("8a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d.jsonl");
        std::fs::write(&written, b"x").unwrap();

        cleanup_fork_artifact("claude", &written);

        assert!(!written.exists());
        assert!(dir.exists(), "引擎会话目录不属于本次分叉，不能删");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 非 UTF-8 的行必须**原样搬过去**：`BufRead::lines()` 遇到它会直接报错，
    /// 与"坏行不使整个分叉失败"的契约相反。
    #[test]
    fn a_non_utf8_line_is_copied_verbatim_instead_of_failing_the_fork() {
        let dir = temp_dir("bad-utf8");
        let source = dir.join("source.jsonl");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"{\"type\":\"x\"}\n");
        bytes.extend_from_slice(&[0xFF, 0xFE, b'\n']); // 非法 UTF-8 的一行
        bytes.extend_from_slice(b"\n"); // 空行：不写出去
        bytes.extend_from_slice(b"{\"type\":\"y\"}\n");
        std::fs::write(&source, &bytes).unwrap();

        let dest = dir.join("branch.jsonl");
        copy_plain_jsonl_prefix("claude", &source, &dest, usize::MAX, |_| false).unwrap();

        let mut expected = Vec::new();
        expected.extend_from_slice(b"{\"type\":\"x\"}\n");
        expected.extend_from_slice(&[0xFF, 0xFE, b'\n']);
        expected.extend_from_slice(b"{\"type\":\"y\"}\n");
        assert_eq!(std::fs::read(&dest).unwrap(), expected);
        let _ = std::fs::remove_dir_all(&dir);
    }
}


/// Codex 分支的落盘路径：`<codex home>/sessions/YYYY/MM/DD/rollout-YYYY-MM-DDTHH-MM-SS-<id>.jsonl`，
/// 日期与时间都取**本地时间**——与 Codex 自己写 rollout 的规则一致（它的文件名与日期
/// 目录都按本地时间），分支混在 Codex 自己的文件里时排序不会错位。
///
/// codex home 从源文件往上找：最近的 `sessions` / `archived_sessions` 目录的父目录。
/// 必须落回 `sessions/`：源会话若已归档（`archived_sessions/rollout-*.jsonl`），分支
/// 跟着落进归档目录，Codex 续接时直接拒绝（"session … is archived"，0.164 实测）。
/// 找不到这样的祖先（非标准布局、测试临时目录）时退回源文件所在目录。
///
/// 时刻由调用方给（生产传 `chrono::Local::now()`）：按 `now` 自带的时区格式化，
/// 绝不先折成 UTC。
pub(super) fn codex_branch_path<Tz: chrono::TimeZone>(
    source_path: &Path,
    target_session_id: &str,
    now: chrono::DateTime<Tz>,
) -> Result<PathBuf, String>
where
    Tz::Offset: std::fmt::Display,
{
    let name = format!(
        "rollout-{}-{target_session_id}.jsonl",
        now.format("%Y-%m-%dT%H-%M-%S")
    );
    let home = source_path.ancestors().skip(1).find_map(|dir| {
        match dir.file_name().and_then(|n| n.to_str()) {
            Some("sessions" | "archived_sessions") => dir.parent(),
            _ => None,
        }
    });
    let dir = match home {
        Some(home) => home
            .join("sessions")
            .join(now.format("%Y").to_string())
            .join(now.format("%m").to_string())
            .join(now.format("%d").to_string()),
        None => source_dir(source_path)?.to_path_buf(),
    };
    Ok(dir.join(name))
}


/// 中间分叉的落盘：把源转录本的前 `keep_records` 条记录复制成目标会话文件。
///
/// **必须在引擎 spawn 之前完成**：两个引擎随后都用普通续接读这个文件
/// （Claude `--resume <新id>`、Codex `thread/resume <新id>`），文件不在就失败。
///
/// 为什么两个引擎都自己复制、不用引擎侧的「原地裁剪」设施（设计稿 §2.4）：
/// - Claude **没有**历史裁剪设施（`--fork-session` 只能从末尾分叉）。
/// - Codex 的 `thread/rollback` 是**追加式**记录（`event_msg/thread_rolled_back`
///   + `num_turns`），被回退的轮次仍然留在转录本里。那样应用时间线会显示
///   模型**已经看不到**的内容——界面与模型上下文不一致。自己裁剪前缀则两者
///   天然一致，且两个引擎共用一套机制。
///
/// 命名、编码与身份改写都在能力表里（`ForkSupport::copy_prefix`），这里只负责
/// 取源会话与调用。复制不能内联成一个"按行搬"的循环：那种循环默认源转录本是
/// **明文 JSONL**，而 dsh 的转录本是多帧 zstd
/// （`history::extract::open_line_reader` 就是为它包了 `zstd::stream::read::Decoder`）
/// ——按行读只会读成二进制垃圾。这是**没写出来的假设**，比一个显式分支更危险：
/// 它不会编译失败，只会在新引擎上悄悄写出一个坏文件。
pub(crate) fn materialize_trimmed_fork(
    db: &crate::db::Db,
    engine: &str,
    source_session_id: &str,
    target_session_id: &str,
    keep_records: usize,
) -> Result<PathBuf, String> {
    let support = ensure_fork_supported(engine)?;
    let source = crate::history::reader::session_meta_by_id(db, engine, source_session_id)?
        .ok_or_else(|| format!("fork source vanished: {source_session_id}"))?;
    // 体积护栏由 `fork_session` 在**解析之前**统一把关
    // （`ensure_fork_source_within_limit`），这里不再重复检查：本函数是它唯一的
    // 调用方，两处判断会变成两个事实来源。
    // 复制前**再解析一次**：检查（体积护栏 / 切点）与复制之间源文件可能换了格式。
    // 不重查就会把压缩字节当明文搬进分支——那份分支能登记成功，却读出 0 条消息。
    let source_path = super::fork_source_path(engine, source_session_id, &source.file_path)?;
    (support.copy_prefix)(&source_path, target_session_id, keep_records)
}


/// 源转录本所在目录：Claude 分支的落盘目录（同目录才能沿用引擎自己的发现规则，也
/// 绕开 workspace 路径编码的所有拼写假设），也是 Codex 找不到 `sessions` 祖先时的退路。
pub(super) fn source_dir(source_path: &Path) -> Result<&Path, String> {
    source_path
        .parent()
        .ok_or_else(|| format!("源转录本没有父目录: {}", source_path.display()))
}


/// 明文 JSONL 的前缀复制骨架：Claude 与 Codex 共用（dsh 是多帧 zstd，由它自己的
/// `copy_prefix` 写，不套这一层）。
///
/// 复制规则（设计稿 §2.3/§2.5）：
/// - 不挑行：辅助记录（`attachment` / `mode` / `system` / `turn_context` …）也要
///   搬，因为会话记录的 `parentUuid` 指向它们，只挑 user/assistant 会把链写坏。
/// - 坏行原样搬过去（CLI 容忍坏行，不为一行坏数据让整个分叉失败）。
/// - 目标用 `create_new`：目标是新 uuid 文件，不可能覆盖已有文件；失败即清理。
///
/// 身份改写由调用方以 `rewrite_identity` 注入（返回"这行改过没有"）：**改写规则
/// 逐引擎不同，故意不统一**——Claude 逐行改 `sessionId`，Codex 只改第一条
/// `session_meta`（见两个 `*_rewrite_identity` 的注释）。
pub(super) fn copy_plain_jsonl_prefix(
    engine: &str,
    source_path: &Path,
    dest: &Path,
    keep_records: usize,
    rewrite_identity: impl Fn(&mut serde_json::Value) -> bool,
) -> Result<PathBuf, String> {
    if dest.exists() {
        // 绝不"复用"同名文件：这个名字带的是**本次调用刚生成**的 UUIDv4，重试
        // 也只会拿到新 id，所以这里撞上同名文件说明那是别人的东西（上一轮失败
        // 留下的、用户手放的、另一个程序写的）。继续用就等于把一个无关转录本
        // 登记成分支——比报错糟得多。`create_new` 本来就拒绝覆盖，这里提前一步
        // 把冲突说清楚。
        return Err(format!("分支转录本路径已被占用: {}", dest.display()));
    }

    let mut reader = crate::history::open_line_reader(engine, source_path)?;
    use std::io::{BufRead, Write};
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|e| format!("创建分支转录本失败: {e}"))?;

    let write_result = (|| -> Result<(), String> {
        // 按**字节**读，不按 `String` 行读：`BufRead::lines()` 遇到非 UTF-8 字节会
        // 直接返回 `InvalidData`，整个分叉跟着失败——而这里的契约是"坏行原样搬过去"。
        // 转录本原则上都是 UTF-8，但只要有一行不是，用户就分叉不了、且报错信息与
        // 真实原因（"这一行不是 UTF-8"）对不上。按字节读之后，能解析成 JSON 的就
        // 改写身份，解不出来的（含非 UTF-8）原样写出，行为与注释一致。
        let mut buffer: Vec<u8> = Vec::new();
        let mut index = 0usize;
        loop {
            if index >= keep_records {
                break;
            }
            buffer.clear();
            let read = reader
                .read_until(b'\n', &mut buffer)
                .map_err(|e| format!("读取源转录本失败: {e}"))?;
            if read == 0 {
                break;
            }
            // 去掉行尾换行（`lines()` 同样会去掉 `\n` 与紧随的 `\r`）。
            if buffer.last() == Some(&b'\n') {
                buffer.pop();
                if buffer.last() == Some(&b'\r') {
                    buffer.pop();
                }
            }
            index += 1;
            // 空行不写出去（与旧行为一致）；行号照旧计入 `keep_records`，因为切点
            // 给的是**源行号**。
            if buffer.iter().all(|byte| byte.is_ascii_whitespace()) {
                continue;
            }
            let rewritten: Vec<u8> = match std::str::from_utf8(&buffer) {
                // 非 UTF-8：原样搬（无法解析 JSON，也就无从改写身份）。
                Err(_) => buffer.clone(),
                Ok(text) => match serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')) {
                    Ok(mut value) => {
                        if rewrite_identity(&mut value) {
                            serde_json::to_string(&value)
                                .map_err(|e| format!("序列化记录失败: {e}"))?
                                .into_bytes()
                        } else {
                            buffer.clone()
                        }
                    }
                    // 坏行（CLI 容忍）原样搬过去，不因为一行坏数据让整个分叉失败。
                    Err(_) => buffer.clone(),
                },
            };
            out.write_all(&rewritten)
                .map_err(|e| format!("写入分支转录本失败: {e}"))?;
            out.write_all(b"\n")
                .map_err(|e| format!("写入分支转录本失败: {e}"))?;
        }
        out.flush().map_err(|e| format!("刷新分支转录本失败: {e}"))
    })();

    if let Err(error) = write_result {
        // 半成品绝不能留在引擎的会话目录里被当成一个真会话：删掉再报错。
        drop(out);
        let _ = std::fs::remove_file(dest);
        return Err(error);
    }
    Ok(dest.to_path_buf())
}


/// Claude 没被点名落盘路径时的推导（`ForkSupport::derive_landing`）。
///
/// 落盘位置与名字：**与源文件同目录** + `<新id>.jsonl`。`--resume` 按文件名 stem
/// 定位转录本，所以名字只能由新 id 决定，不能带别的东西；行内的 `sessionId` 必须
/// 与它一致（见 `claude_rewrite_identity`）。
pub(super) fn claude_derive_landing(source_path: &Path, target_session_id: &str) -> Result<PathBuf, String> {
    Ok(source_dir(source_path)?.join(format!("{target_session_id}.jsonl")))
}


/// Claude 的身份改写：**逐行**改顶层 `sessionId`（文件名 stem 与行内 id 必须一致，
/// CLI 按 stem 定位）。没有这个键的记录（辅助记录、坏行）原样搬。
pub(super) fn claude_rewrite_identity(value: &mut serde_json::Value, target_session_id: &str) -> bool {
    let Some(object) = value.as_object_mut() else {
        return false;
    };
    if !object.contains_key("sessionId") {
        return false;
    }
    object.insert(
        "sessionId".to_string(),
        serde_json::Value::String(target_session_id.to_string()),
    );
    true
}


/// Claude 的前缀复制：明文 JSONL 按行搬，逐行改身份（见 `claude_rewrite_identity`）。
pub(super) fn claude_copy_prefix(
    source_path: &Path,
    target_session_id: &str,
    keep_records: usize,
) -> Result<PathBuf, String> {
    let dest = claude_derive_landing(source_path, target_session_id)?;
    copy_plain_jsonl_prefix("claude", source_path, &dest, keep_records, |value| {
        claude_rewrite_identity(value, target_session_id)
    })
}


/// Codex 的前缀复制：按解压后行号写出明文 JSONL，身份只改**第一条** `session_meta`
/// （见 `codex_rewrite_identity`）。落盘位置与命名见 `codex_branch_path`。
///
/// `discovery.rs` 的 `codex_candidates()` 只收 `rollout-*.jsonl[.zst]`（按
/// `starts_with("rollout-")` 判断），写成 `<新id>.jsonl` 会被自己的扫描器永久忽略——
/// 登记时也就拿不到路径、分支页签读不到历史。
///
/// 这里也是 Codex 的 `derive_landing` 为 `None` 的原因：名字里的时间戳是**落盘
/// 那一刻**取的，事后推不出同名文件。
///
/// 只改第一条：较早版本 Codex 的原生分叉会把父会话的 `session_meta` 一并回放进
/// 子文件，那一行描述的是父会话，原样保留（用量统计等读者也只认第一条）。
pub(super) fn codex_copy_prefix(
    source_path: &Path,
    target_session_id: &str,
    keep_records: usize,
) -> Result<PathBuf, String> {
    let _guard = crate::history::codex_image_budget::read_guard(source_path)?;
    let dest = codex_branch_path(source_path, target_session_id, chrono::Local::now())?;
    // 日期目录按需新建；回滚只删文件、**故意**留下可能空着的日期目录：Codex 自己也会
    // 建同样的目录，这里删它可能与 Codex 正要在其中写新 rollout 的那一刻撞上。
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建分支会话目录失败: {e}"))?;
    }
    let rewritten = std::cell::Cell::new(false);
    copy_plain_jsonl_prefix("codex", source_path, &dest, keep_records, |value| {
        if rewritten.get() || !codex_rewrite_identity(value, target_session_id) {
            return false;
        }
        rewritten.set(true);
        true
    })
}


/// Codex 的身份改写：线程身份在 `session_meta.payload`，按 Codex 原生分叉的形状改
/// （0.164 实测 `codex exec fork` 的写法）：
/// - `id` → 新 id：Codex 按它（与文件名里的 id）找到这条线程；
/// - `session_id`（0.16x 起才有）→ 新 id：Codex 把它当会话号显示、当提示缓存键；
///   留着源会话的值，分支在 Codex 眼里就和源会话"同一户"；
/// - `forked_from_id` → 源 id，**已有则保留**：它是血缘标记，用量统计按它把分支里
///   复制过来的旧记录归到同一条血缘、不重复计数（`usage_stats::parsers::codex`）。
///   源会话本身是原生分叉时，它的 `forked_from_id` 与 `history_base` 一起指向祖先，
///   覆盖掉会让两者互相矛盾。
///
/// 这一行里的其余字段（含 `history_base`）原样保留。实测 0.164 续接以上形状的
/// 分支：模型拿到的上下文与源会话该轮之前完全一致，没有重复。
///
/// **不动 `cwd`**：分支必然与源会话同工作区，rollout 里记的就是正确路径；改写它
/// 等于引入一个可能不一致的来源（DB 的 workspace_path vs rollout 的 cwd），只会
/// 在两者拼写不同时悄悄把分支跑到别处。少改一个字段就少一个出错面。
pub(super) fn codex_rewrite_identity(value: &mut serde_json::Value, target_session_id: &str) -> bool {
    let Some(object) = value.as_object_mut() else {
        return false;
    };
    if object.get("type").and_then(serde_json::Value::as_str) != Some("session_meta") {
        return false;
    }
    let Some(payload) = object
        .get_mut("payload")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return false;
    };
    let target = serde_json::Value::String(target_session_id.to_string());
    let source_id = payload
        .insert("id".to_string(), target.clone())
        .and_then(|old| old.as_str().map(str::to_string))
        .filter(|old| !old.trim().is_empty() && old != target_session_id);
    if payload.contains_key("session_id") {
        payload.insert("session_id".to_string(), target);
    }
    // 已有的非空血缘原样保留；缺失、`null` 或空串才补上源 id。
    let has_lineage = payload
        .get("forked_from_id")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|parent| !parent.trim().is_empty());
    if let (false, Some(source_id)) = (has_lineage, source_id) {
        payload.insert(
            "forked_from_id".to_string(),
            serde_json::Value::String(source_id),
        );
    }
    true
}


/// 把源会话的内部帧身份整份复制到分支（设计稿 §4.1 步骤 7），**一条语句**。
///
/// 为什么不用设计稿点名的 `db.record_accepted_internal_frame_hash`：那是个按条写入
/// 的 helper，**没有任何上限**（上限只存在于 IPC 命令
/// `reader::record_accepted_internal_frame` 里），逐条调用会让一次分叉产生 2N 条
/// 语句（每条还各删一次 `fts_state`）；它返回的 `Ok(false)` 意思是"这条身份已经
/// 在了"，与"超限"毫无关系。这里的复制是 `INSERT ... SELECT`：一次读写、与源集合
/// 一一对应，并按与那条 IPC 路径**同一组常量**把关。
///
/// 装不下就报错，而不是少复制几条：少复制意味着分支会把本该隐藏的内部帧显示出来，
/// 而命令仍报成功——从界面上看不出分支与源会话的差别。这与
/// `record_accepted_internal_frame` 在上限处报错是同一个理由。
pub(super) fn copy_accepted_frames(
    conn: &rusqlite::Connection,
    engine: &str,
    source_session_id: &str,
    target_session_id: &str,
    workspace_path: &str,
    source_count: usize,
) -> Result<(), String> {
    if source_count == 0 {
        return Ok(());
    }
    // 与 IPC 那条路径同一把尺子：先看分支这一行自己还剩多少，再看全表。
    let (target_count, total): (i64, i64) = conn
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM accepted_internal_frames
                  WHERE engine=?1 AND session_id=?2),
                (SELECT COUNT(*) FROM accepted_internal_frames)",
            rusqlite::params![engine, target_session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|e| format!("读取已记录的内部帧身份数失败: {e}"))?;
    let headroom = (MAX_RECORDED_FRAMES_PER_SESSION - target_count)
        .min(MAX_RECORDED_FRAMES_TOTAL - total)
        .max(0);
    if source_count as i64 > headroom {
        return Err(format!(
            "已记录的内部帧身份已达上限（每会话 {MAX_RECORDED_FRAMES_PER_SESSION} / 全局 {MAX_RECORDED_FRAMES_TOTAL}），无法把源会话的 {source_count} 条身份复制到分支，分叉已取消"
        ));
    }
    conn.execute(
        "INSERT OR IGNORE INTO accepted_internal_frames(engine, session_id, frame_hash, workspace_path)
         SELECT ?1, ?2, frame_hash, ?3 FROM accepted_internal_frames
          WHERE engine=?1 AND session_id=?4
          ORDER BY rowid
          LIMIT ?5",
        rusqlite::params![
            engine,
            target_session_id,
            workspace_path,
            source_session_id,
            source_count as i64
        ],
    )
    .map_err(|e| format!("复制已记录的内部帧身份失败: {e}"))?;
    // 与 IPC 那条路径同一个理由：FTS 标记只看文件 stat + INDEX_VERSION，而分支
    // 转录本里搬过来的内部帧可能已经被索引过，不删标记它们就永久可搜。整批删
    // 一次就够，不必每插入一条删一次。
    conn.execute(
        "DELETE FROM fts_state WHERE engine=?1 AND session_id=?2",
        rusqlite::params![engine, target_session_id],
    )
    .map_err(|e| format!("重置分支会话索引标记失败: {e}"))?;
    Ok(())
}


/// 分叉落地后把新会话登记进应用自己的表。
///
/// 前缀文件先由 `materialize_trimmed_fork` 写好，随后必须补上这一行，否则：
///   - 侧栏不会出现这条分支（`emit_sessions_changed` 只重读表、不重扫）；
///   - 打开分叉 tab 时 `load_session_page` 会报 `session not found`。
///
/// 会话记忆（model / effort / provider）从**源会话**复制；标题由**调用方**给定
/// （`fork_session` 已用 `next_fork_title` 拼好 `<源会话当前名> (fork #N)`），
/// 调用方没给才退回来源的当前名本身。
/// `explicit_path` 可点名转录本真正的落盘路径（省略时按能力表推导：
/// `ForkSupport::derive_landing`；推不出来的引擎 `file_path` 留空交给扫描器补）。
/// 文件还不存在就返回 `Ok(false)`，绝不登记一条指向不存在文件的记录；**调用方
/// 必须把 `false` 当失败**（`register_fork_or_rollback` 会连文件一起回滚）。
pub(crate) fn register_fork_landing_with_path(
    db: &crate::db::Db,
    engine: &str,
    source_session_id: &str,
    target_session_id: &str,
    explicit_path: Option<&str>,
    title: Option<&str>,
    degraded: &mut Vec<String>,
) -> Result<bool, String> {
    let source = crate::history::reader::session_meta_by_id(db, engine, source_session_id)?
        .ok_or_else(|| format!("fork source vanished: {source_session_id}"))?;
    let target = landing_target(engine, &source, target_session_id, explicit_path)?;
    if target.as_ref().is_some_and(|target| !target.is_file()) {
        // 文件不在就拒绝登记（`Ok(false)`），绝不写一行指向不存在文件的记录。
        // 调用方**必须**把它当失败（见 `register_fork_or_rollback`）：没有
        // "下一次发送再试"这条路，命令报成功而表里没有行就是半状态。
        return Ok(false);
    }
    // 帧身份：复制源会话的记录集（设计稿 §4.1 步骤 7）。不复制的话，分支里被
    // 隐藏的 CCGUI 内部帧会重新显示出来——新 id 的记录集为空，等于"从未接受过
    // 任何帧"。分支摘要也要按这套身份算（决定哪些帧该被隐藏），所以先取出来。
    let (frames, _) = db.accepted_internal_frames(engine, source_session_id)?;
    if engine == "claude" {
        if let Some(path) = target.as_deref() {
            crate::history::claude_sessions::append_title(path, &branch_custom_title(title, &source))?;
        }
    }
    let row = branch_row(engine, target.as_deref(), &frames, &source, title)?;
    // 一条消息都读不出来，而源会话是有内容的：这条分支是从空/只剩文件头的副本切
    // 出来的（评审实测：移走压缩版、只放回一行完整 `session_meta` 的明文后，分叉
    // 照样报成功，新行 `message_count=0`）。宁可报错回滚，也不登记一条空分支。
    if row.message_count == 0 && source.message_count > 0 {
        if let Some(path) = target.as_deref() {
            return Err(format!(
                "分支转录本没有可读消息（源会话有 {} 条）: {}",
                source.message_count,
                path.display()
            ));
        }
    }
    insert_branch_rows(
        db,
        engine,
        source_session_id,
        target_session_id,
        &source.workspace_path,
        frames.len(),
        &row,
    )?;
    inherit_session_memory(db, engine, target_session_id, &source, degraded);
    Ok(true)
}


/// 分支转录本的落盘路径；`None` = 这个引擎推不出来、调用方也没点名。
///
/// 与 §2.5 的身份规则一致：能推导落盘路径的引擎（Claude 按**文件名 stem**
/// 定位，位置就是源文件所在目录——直接复用，绕开 workspace 路径编码的所有
/// 拼写假设）走 `ForkSupport::derive_landing`；推不出来的引擎（Codex 的
/// rollout 名由 `materialize_trimmed_fork` 按 `rollout-<ts>-<id>.jsonl` 自己
/// 起名、并由调用方**点名**报上来）宁可留空 `file_path` 交给扫描器补，也不猜
/// 一个可能不对的路径。
fn landing_target(
    engine: &str,
    source: &crate::history::SessionMeta,
    target_session_id: &str,
    explicit_path: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    match explicit_path {
        // 调用方点名了落盘路径：直接用它。
        Some(path) if !path.trim().is_empty() => Ok(Some(PathBuf::from(path))),
        _ => match fork_support(engine).and_then(|support| support.derive_landing) {
            Some(derive_landing) => {
                derive_landing(Path::new(&source.file_path), target_session_id).map(Some)
            }
            // 既没报路径、又推不出来：不猜文件名，先登记一行让分支在侧栏出现，
            // `file_path` 留空交给扫描器补。
            None => Ok(None),
        },
    }
}


/// 分支在 `sessions` 表里那一行的取值。
struct BranchRow {
    file_path: String,
    file_size: i64,
    file_mtime_ms: i64,
    /// 转录本推导标题（`title` 列）——**不是**分支标题，见 `branch_row`。
    title: String,
    preview: String,
    created_at: Option<i64>,
    updated_at: Option<i64>,
    message_count: i64,
    /// 分支标题（`custom_title` 列），分支编号的唯一来源。
    custom_title: String,
}


/// 从真实文件读出分支行的取值（标题/预览/时间/条数都由解析得出，不臆测）。
/// 路径未知（调用方没点名、能力表也推不出来，见 `landing_target`）时留空统计值，
/// 扫描器随后补齐。
fn branch_row(
    engine: &str,
    target: Option<&Path>,
    frames: &std::collections::HashSet<String>,
    source: &crate::history::SessionMeta,
    title: Option<&str>,
) -> Result<BranchRow, String> {
    let (summary, file_size, file_mtime_ms) = match target {
        Some(path) => {
            let summary = crate::history::scan_summary_file(engine, path, frames)?;
            let (size, mtime_ms) = crate::history::stat_signature(path)
                .ok_or_else(|| format!("无法读取分支转录本: {}", path.display()))?;
            (summary, size, mtime_ms)
        }
        None => (
            crate::history::ScanSummary {
                native_title: None,
                native_title_error: None,
                title: String::new(),
                preview: String::new(),
                first_ts: None,
                last_ts: None,
                message_count: 0,
            },
            0,
            0,
        ),
    };
    // ⚠️ `title` 列必须写**扫描推导出来的标题**（`summary.title`），不能写分支标
    // 题。两列共用同一个值会同时坏两件事：
    //
    //   1. `title` 本该是"转录本第一条用户消息"，写成 `… (fork #N)` 就让这一行的
    //      `title` 在一段时间内是假的——未重扫的行在侧栏回退显示分支标题，重扫过的
    //      行显示推导标题，同一批分支显示不一致。
    //   2. `title` 是**未改名会话的有效名**（`taken_titles` 两列先折成一个名字），
    //      于是分支自己会被数成源会话的同级：`A` 的 #1 分支把标题写进 `title`
    //      之后，下一个分支从「同级最大值」算出来就是 #3（#1 是它自己）。等某次
    //      重扫把 `title` 覆盖成推导标题，编号又变回 #2——**同一个操作因中间是否
    //      发生重扫而拿到不同编号**。
    //
    // 结论：分支编号只由 `custom_title` 决定；`title` 只做转录本的忠实投影。
    Ok(BranchRow {
        file_path: target
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default(),
        file_size,
        file_mtime_ms,
        title: summary.title.trim().to_string(),
        preview: summary.preview,
        created_at: summary.first_ts.or(Some(file_mtime_ms)),
        updated_at: summary.last_ts.or(Some(file_mtime_ms)),
        message_count: summary.message_count,
        custom_title: branch_custom_title(title, source),
    })
}


/// `custom_title`（侧栏标签）用**调用方给的分支标题**：`fork_session` 已经用
/// `next_fork_title` 拼好 `<源会话当前名> (fork #N)`（后缀语言中立，不需要前端
/// 造句）。调用方没给就退回来源的当前名本身——**不加后缀**：宁可少一个标记，
/// 也不在这里写死一种语言的后缀。
fn branch_custom_title(title: Option<&str>, source: &crate::history::SessionMeta) -> String {
    title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            source
                .custom_title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| source.title.clone())
        })
        .trim()
        .to_string()
}


/// 内部帧身份 + `sessions` 行 + `custom_title` 写在**同一个事务**里（形状照
/// scanner.rs 的既有写法：`db.0.lock()` → `conn.transaction()`）：三条写入要么
/// 全成、要么全不成。INSERT 成功而 UPDATE 失败会留下一条没有标题的孤儿行；
/// 帧身份写进去而 `sessions` 行没写成，会留下一个没有会话的记录集——扫描和
/// `remove_workspace` 都再也认不出它，而调用方只删得掉文件。
fn insert_branch_rows(
    db: &crate::db::Db,
    engine: &str,
    source_session_id: &str,
    target_session_id: &str,
    workspace_path: &str,
    source_frame_count: usize,
    row: &BranchRow,
) -> Result<(), String> {
    let mut conn = db.0.lock();
    let tx = conn
        .transaction()
        .map_err(|e| format!("开始登记事务失败: {e}"))?;
    copy_accepted_frames(
        &tx,
        engine,
        source_session_id,
        target_session_id,
        workspace_path,
        source_frame_count,
    )?;
    // 写进 sessions 行的是**复制后**的记录集签名，所以在同一个事务里按目标
    // 会话重新派生：省略该列会得到 ''（该列 NOT NULL DEFAULT ''），与
    // accepted_internal_frames 派生出来的值不一致——扫描器据此判断"这一行有
    // 哪些帧被隐藏"，签名不对就会重新显示或漏隐藏。
    let (_, signature) =
        crate::db::accepted_internal_frames_from(&tx, engine, target_session_id)?;
    tx.execute(
        "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size,
                              file_mtime_ms, title, preview, created_at, updated_at,
                              message_count, accepted_frames_signature)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
         ON CONFLICT(engine, session_id) DO UPDATE SET
            workspace_path=excluded.workspace_path,
            file_path=excluded.file_path,
            file_size=excluded.file_size,
            file_mtime_ms=excluded.file_mtime_ms,
            title=excluded.title,
            preview=excluded.preview,
            updated_at=excluded.updated_at,
            message_count=excluded.message_count,
            accepted_frames_signature=excluded.accepted_frames_signature",
        rusqlite::params![
            engine,
            target_session_id,
            workspace_path,
            row.file_path,
            row.file_size,
            row.file_mtime_ms,
            row.title,
            row.preview,
            row.created_at,
            row.updated_at,
            row.message_count,
            signature,
        ],
    )
    .map_err(|e| format!("登记分支会话失败: {e}"))?;
    // 分叉登记要显式设 custom_title，否则侧栏会退回
    // 从转录本推导的原标题，看不出这是分支。分支编号的唯一来源就是这一列。
    tx.execute(
        "UPDATE sessions SET custom_title=?3 WHERE engine=?1 AND session_id=?2",
        rusqlite::params![engine, target_session_id, row.custom_title],
    )
    .map_err(|e| format!("设置分支标题失败: {e}"))?;
    tx.commit()
        .map_err(|e| format!("登记分支会话失败: {e}"))
}


/// 会话记忆三行：复用现成 helper，不手写 SQL（设计稿 §4.1 步骤 9）。
///
/// 写失败**不回滚**分支——文件和 `sessions` 行此刻都已成立，为三行"记住上次用的
/// 模型"把整个分支删掉是本末倒置。但也**不能静默**：静默的后果是分支悄悄用引擎默认
/// 模型跑，用户以为是原会话那一套。所以逐项记日志、如实报告降级，不留 `let _ =`。
fn inherit_session_memory(
    db: &crate::db::Db,
    engine: &str,
    target_session_id: &str,
    source: &crate::history::SessionMeta,
    degraded: &mut Vec<String>,
) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let present = |value: &Option<String>| value.clone().filter(|v| !v.trim().is_empty());
    if let Some(model) = present(&source.model) {
        if let Err(e) = db.remember_session_model(engine, target_session_id, &model, now) {
            degraded.push("model".into());
            eprintln!("[fork] 分支 {target_session_id} 未能继承模型（{e}）");
        }
    }
    if let Some(effort) = present(&source.effort) {
        if let Err(e) = db.remember_session_effort(engine, target_session_id, &effort, now) {
            degraded.push("effort".into());
            eprintln!("[fork] 分支 {target_session_id} 未能继承思考档位（{e}）");
        }
    }
    if let Some(provider) = present(&source.provider) {
        if let Err(e) = db.remember_session_provider(engine, target_session_id, &provider, now) {
            degraded.push("provider".into());
            eprintln!("[fork] 分支 {target_session_id} 未能继承供应商（{e}）");
        }
    }
}

