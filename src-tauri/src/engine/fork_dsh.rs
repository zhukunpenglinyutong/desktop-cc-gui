//! dsh 的分叉能力行（`ForkSupport`）。
//!
//! 为什么单独一个文件：dsh 与 Claude/Codex 的差异不只是"路径拼法"，而是**落盘
//! 形状整条都不同**——转录本是**多帧 zstd**（`<dsh home>/sessions/<cwd-slug>/
//! session-<uuid>/session.v<N>.jsonl.zstd`），明文 `BufReader::lines()` 读出来是
//! 二进制垃圾；切点也不是"第 n 条 user 记录"（一轮里可以有好几条 `user/message`），
//! 而是锚点轮的 `turn/end`。`fork/mod.rs` 顶部的能力表注释就点名了这种情况：把实现
//! 放进新文件，表里加一行指向它。
//!
//! 下面这些是 dsh 磁盘格式的既有事实，别再重新推导：
//! - 每个会话目录里**恰好一个**转录本文件，名字 `session.v<N>.jsonl.zstd`，
//!   `N` 等于首行 header 的 `version`。
//! - 首行 header 是身份：`{"type":"session","version":4,"id":"session-<uuid>",
//!   "cwd":"…",…}`；`id` 必须与**所在目录名**逐字相等（两边都是
//!   `session-<uuid>`）。
//! - 轮次由 `turn/start` … `turn/end` 界定，一轮里可以有多条 `user/message`
//!   （子代理回报、`system-reminder`、自动检查点）。

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::fork::{is_uuid, ForkAnchor};
use crate::history::Message;

/// 会话 id 前缀。dsh 的目录名与 header 的 `id` 都用它，两者是同一个字符串。
const DSH_SESSION_PREFIX: &str = "session-";

/// 转录本文件名主干（`session.v<N>.jsonl.zstd`；`<N>` 与后缀的解析归
/// `history::discovery::dsh_log_generation`，这里只借用它的结果，不另写一份）。
const DSH_LOG_STEM: &str = "session";

/// dsh 在分叉**能力表**里的那一行。
///
/// 放在这里而不是 `fork/mod.rs`：行里挂的三个函数都定义在本模块，把"能力 + 实现"
/// 留在一处，新增引擎时只需新建一个文件 + 在表里加一个名字。
pub(crate) const DSH_FORK: super::fork::ForkSupport = super::fork::ForkSupport {
    engine: "dsh",
    source_id_ok,
    target_id: new_prefixed_uuid,
    keep_count,
    copy_prefix,
    derive_landing: Some(derive_landing),
    cleanup: remove_written_transcript_and_dir,
};

/// dsh 的分支产物是**目录 + 目录里的转录本**，回滚要一起删。
///
/// 只删文件会留下一个空目录：那个 `session-<uuid>` 仍然占着 id，下次拿到同一个 id
/// 复用时会撞上 `copy_prefix` 的"目录已被占用"判定（它会拒绝在非空目录里写），
/// 而 `dsh_candidates()` 也一直把这个空目录当成一个候选。
///
/// `remove_dir` 只删**空**目录：目录非空说明里面还有别的东西，那时保留比误删安全。
fn remove_written_transcript_and_dir(written: &Path) {
    let _ = std::fs::remove_file(written);
    if let Some(dir) = written.parent() {
        let _ = std::fs::remove_dir(dir);
    }
}

/// dsh 能当分叉来源的会话 id 形状：`session-<uuid>`（真实值，目录名与 header 的
/// `id` 都是它），也收**裸 uuid**（老数据里出现过同形目录，调用方少写一截前缀
/// 时也不该被判成"不是合法 id"）。
///
/// 不能统一成 `is_uuid`（那是 Claude 的文件名约束）：它会把 dsh 的真实 id 全挡在
/// 门外；分支新 id 的形态见 `new_prefixed_uuid`，与本项无关。
pub(crate) fn source_id_ok(session_id: &str) -> bool {
    match session_id.strip_prefix(DSH_SESSION_PREFIX) {
        Some(rest) => !rest.is_empty() && is_uuid(rest),
        None => is_uuid(session_id),
    }
}

/// 转录本文件名：`session.v<N>.jsonl.zstd`。`N` 是**文件名**里的世代号，落盘时
/// 按源文件的世代重命名，所以它是名字的一部分。
///
/// ⚠️ **世代 0 的规范写法是裸名 `session.jsonl.zstd`，不是 `session.v0.jsonl.zstd`**。
/// `dsh_log_generation` 把裸名定为世代 0，并**显式拒绝**以 `0` 开头的世代号
/// （`digits.starts_with('0')` → `None`），因为 dsh 自己不产出前导零。所以这里必须跟着
/// 它的口径走：写成 `session.v0.…` 的话 `dsh_session_log()` 会当成不认识的文件跳过，
/// 分支在扫描器眼里等于不存在——命令报成功、库里也有行，但文件永不刷新、按文件名
/// 解析世代的一方（host 的 resume）也找不到它，表现就是"分支静默没有上下文"。
fn transcript_name(generation: u32) -> String {
    if generation == 0 {
        return format!("{DSH_LOG_STEM}.jsonl.zstd");
    }
    format!("{DSH_LOG_STEM}.v{generation}.jsonl.zstd")
}

/// 源转录本文件名 → 世代号。取不到说明这个文件根本不是 dsh 会话日志。
fn transcript_generation(source_path: &Path) -> Result<u32, String> {
    let name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("源转录本文件名不可读: {}", source_path.display()))?;
    crate::history::discovery::dsh_log_generation(name)
        .ok_or_else(|| format!("源转录本不是 dsh 会话日志（session.v<N>.jsonl.zstd）: {name}"))
}

/// 源会话目录名 → 分支目录名：`session-<新 id>`。
///
/// 两个身份必须**是同一个字符串**：目录名与 header 的 `id`（`discovery.rs` 的
/// `identify_head` 读 header、`dsh_candidates()` 读目录，两边都要认出这条分支，
/// 对不上就会一边扫得到、一边读不出）。
///
/// **幂等**：分支 id 现在本身就是 `session-<uuid>`（`DSH_FORK.target_id`），这里不能再
/// 无脑拼一次，否则会得到 `session-session-<uuid>`。同时保留补前缀的能力，好让裸 UUID
/// 形态的调用方（老数据、测试）也能用。
fn branch_session_id(target_session_id: &str) -> String {
    if target_session_id.starts_with(DSH_SESSION_PREFIX) {
        target_session_id.to_string()
    } else {
        format!("{DSH_SESSION_PREFIX}{target_session_id}")
    }
}

/// 分支新 id（dsh）：**带 `session-` 前缀**的 UUIDv4。
///
/// 这是 dsh 的规范形态：目录名、header 的 `id`、host 自己建的投影缓存键都是它。磁盘
/// 上带前缀、DB 行与传给 host 的却是裸 UUID 时，host 会用裸 id 另建一份投影
/// （`inheritedEventCount: 0`），模型看不到继承的对话。
fn new_prefixed_uuid() -> String {
    format!("{DSH_SESSION_PREFIX}{}", uuid::Uuid::new_v4())
}

/// 分支落盘路径：与源会话目录**同级**（同一个 cwd-slug 目录下）+ `session-<新 id>/`
/// + 源文件同一个世代名。
///
/// 同级沿用引擎自己的发现规则（`<dsh home>/sessions/<cwd-slug>/session-<id>/`），
/// 从根上绕开 cwd-slug 编码的所有拼写假设。
fn derive_landing(source_path: &Path, target_session_id: &str) -> Result<PathBuf, String> {
    Ok(branch_dir(source_path, target_session_id)?
        .join(transcript_name(transcript_generation(source_path)?)))
}

/// 分支目录：`<cwd-slug 目录>/session-<新 id>`。
///
/// ⚠️ 必须是**源会话目录的父目录**（即 cwd-slug 目录），不能是源会话目录本身：
/// dsh 的会话是 slug 目录下的**兄弟**（`sessions/<slug>/session-<a>/`、
/// `sessions/<slug>/session-<b>/`）。写成 `<源会话目录>/session-<新 id>` 会把一个
/// 合法会话**塞进另一个会话的目录里**——既不在 dsh 的发现范围内，也会让
/// `delete_session_disk` 的结构校验把源会话目录看成"有多余内容"。
/// 命名只此一份，落盘与推导共用。
fn branch_dir(source_path: &Path, target_session_id: &str) -> Result<PathBuf, String> {
    let slug_dir = source_dir(source_path)?
        .parent()
        .ok_or_else(|| format!("源会话目录没有父目录: {}", source_path.display()))?;
    Ok(slug_dir.join(branch_session_id(target_session_id)))
}

/// 源**会话目录**（`…/session-<源 id>`），即转录本文件所在目录。
fn source_dir(source_path: &Path) -> Result<&Path, String> {
    source_path
        .parent()
        .ok_or_else(|| format!("源转录本没有父目录: {}", source_path.display()))
}

/// 事件类型：dsh 的类型在顶层（`turn/start` / `turn/end` / `user/message` …）。
fn line_type(value: &serde_json::Value) -> Option<&str> {
    value.get("type").and_then(serde_json::Value::as_str)
}

/// dsh 的记录级切点：**锚点轮的 `turn/end` 之后**。
///
/// 为什么不能照 Claude 那样切在"下一条 user 记录"上：dsh 一轮里可以有多条
/// `user/message`（子代理回报、`system-reminder`、自动检查点），按 user 记录切
/// 会**切进某一轮中间**，留下没有 `turn/end` 的残轮。这与 Codex 必须切在
/// `task_complete` 之后是同一个理由，只是各自的结束标记不同（故意不统一）。
///
/// 锚点轮**包含**在分支里（用户点的那一轮必须留下），所以切点是"该轮结束、下一轮
/// 开始"处 = `turn/end` 的**下一行**。`turn/end` 之后、下一条 `turn/start` 之前
/// 的记录跟着锚点轮走，不会漏。
///
/// 锚点轮没有 `turn/end`（未完成轮、转录本被截过）→ `None`：调用方据此明确报错，
/// 绝不退化成"取到文件末尾"——那会派生出内容不是用户所点的分支。
///
/// 轮号用**文件里 `turn/start` 的出现次序**数，不读 payload 里的 `turn` 字段：
/// 那个字段在本仓库里没有任何被验证过的形状（`dsh_session.rs` 只在 follow 流上
/// 处理 `turn/end`，没有存盘样本），拿它当判据等于把切点建在猜测上。
///
/// ⚠️ **不能把 `anchor_turn` 的返回值直接当轮号。** 它数的是**可见 user 消息**条数
/// （`anchor_hit_index` 的命中位置之前有几条 user 消息），而这里的轮界是
/// `turn/start`——dsh 的一轮里可以有多条可见 user 消息（子代理回报、自动 checkpoint）。
/// 两者在 1:1 时相等，一旦某轮不是 1:1，
/// 序号就会错位：锚点落在某轮的第二条 user 消息上时，按序号算出来的"轮"要么不存在
/// （→ 报定位失败，而用户明明看得见这条消息），要么是**更晚的一轮**（→ 分支静默
/// 多带了内容）。
///
/// 所以这里分两步：先用 `anchor_turn` 拿到"锚点是第几条可见 user 消息"（**只此一份**
/// 命中判据），再用 `user_row_lines`（与解析器同一条提取器 + 规范化流水线）拿到
/// 那条消息的源行号，从那一行往后找它所在轮的 `turn/end`，切在它上面。
pub(crate) fn keep_count(
    path: &Path,
    anchor: &ForkAnchor,
    parsed: &[Message],
    accepted_frames: &HashSet<String>,
) -> Option<usize> {
    // 锚点是全文件第几条**可见 user 消息**（0 起）——命中判据只有 `anchor_turn` 这一份。
    let anchor_user_ordinal = super::fork::anchor_turn(parsed, anchor)?;

    // 锚点那条消息落在**第几行**：与 `parse_session_file` 同一条提取器 + 规范化流水线
    // （`user_row_lines`）。⚠️ 不能自己拿 `dsh_user_message_text` 数原始行——那只是
    // "有没有文本"的快速判断，不经过 `normalize_extracted_row`，遇到整条都是注入块
    // 或内部帧的 `user/message` 时会多算，序号比锚点大，切点提前一轮。Codex 曾经
    // 就是这么错的（见 `fork/anchor.rs` 的 `fork_keep_count_codex`）。
    let user_lines = {
        let reader = crate::history::open_line_reader("dsh", path).ok()?;
        crate::history::user_row_lines("dsh", reader, accepted_frames)
    };
    let anchor_line = *user_lines.get(anchor_user_ordinal)?;
    // 哨兵 `usize::MAX` 只会在锚点序号超出可见 user 条数时取到，而 `anchor_turn` 的
    // 序号一定落在范围内。
    if anchor_line == usize::MAX {
        return None;
    }

    // 第二轮：从锚点那一行往后找 `turn/end`，切在它上面（含该行）。
    //
    // **不能**改成"数第几轮的 `turn/end`"：dsh 的一轮里可以有多条可见 user 消息，
    // 轮号与 user 序号在 1:1 时才相等。按锚点**行号**往后找轮尾就没有这个假设。
    let reader = crate::history::open_line_reader("dsh", path).ok()?;
    use std::io::BufRead;
    for (index, line) in reader.lines().enumerate() {
        if index < anchor_line {
            continue;
        }
        let Ok(line) = line else { continue };
        let Some(value) = super::fork::parse_json_line(&line) else {
            continue;
        };
        if line_type(&value) == Some("turn/end") {
            let cut = index + 1;
            // 与 codex / Claude 对齐：锚点是最后一轮时整份文件都被搬走，返回
            // `usize::MAX`（`at_tip`），而不是"文件全搬了但 at_tip=false"。
            let has_later_user = user_lines
                .iter()
                .any(|line| *line != usize::MAX && *line > index);
            return Some(if has_later_user { cut } else { usize::MAX });
        }
    }
    // 锚点轮没有 `turn/end`（还在跑）：不猜，报定位失败。
    None
}

/// dsh 的前缀复制：按行读**解码后**的 NDJSON，只改首行 header 的 `id`，再以
/// zstd 写回 `<源目录>/session-<新 id>/session.v<N>.jsonl.zstd`。
///
/// 三个"为什么"：
/// - **读必须走 `history::open_line_reader`**：它是全仓唯一一处知道 dsh 是
///   zstd、且要跨帧拼到 EOF 的地方。自己再包一层就是第二个事实来源。
/// - **只改 header 的 `id`，不动 `cwd`**：与 Codex 同一条理由——分支按定义就在
///   同一个工作区，转录本里记的 cwd 已经是对的；改写它等于引入第二个可能不一致
///   的来源（DB 的 `workspace_path` vs 转录本的 `cwd`），只会在两者拼写不同时把
///   分支悄悄跑到别处。少改一个字段就少一个出错面。
/// - **目录名与 header 的 `id` 必须逐字相等**：所以 `id` 写成
///   `session-<新 id>`（分支目录叫什么，header 就写什么），而不是裸 uuid。落盘
///   成功后返回的也是这个目录里的**转录本文件路径**（调用方拿它做 `file_path`
///   登记，回滚时照着删文件）。
///
/// 落盘约定：目标目录必须**不存在或为空**（非空就是别人的东西，明确报错而不是
/// 覆盖）。用 `create_new` 独占创建转录本，写入失败仅清理本次产物，
/// 不递归删除可能已有其他文件的目录。
pub(crate) fn copy_prefix(
    source_path: &Path,
    target_session_id: &str,
    keep_records: usize,
) -> Result<PathBuf, String> {
    let generation = transcript_generation(source_path)?;
    let dir = branch_dir(source_path, target_session_id)?;
    let dest = dir.join(transcript_name(generation));

    // 目标目录名带的是**本次调用刚生成**的 UUIDv4：已经存在说明那是别人的东西
    // （上一轮失败留下的、用户手放的）。空目录可以继续用（上一次失败已经被
    // 清干净），非空一律拒绝——`remove_dir_all` 别人的目录比报错糟得多。
    if let Ok(entries) = std::fs::read_dir(&dir) {
        if entries.into_iter().next().is_some() {
            return Err(format!("分支会话目录已被占用: {}", dir.display()));
        }
    }

    let reader = crate::history::open_line_reader("dsh", source_path)?;
    use std::io::BufRead;

    let mut lines = reader.lines();
    // 首行必须是 header：身份所在，也是唯一一行要改的。读不到/解不出来就明确
    // 失败，绝不写一个没有 header 的分支。
    let header_line = match lines.next() {
        Some(Ok(line)) => line,
        Some(Err(error)) => return Err(format!("读取源转录本失败: {error}")),
        None => return Err("源转录本为空（没有 header）".into()),
    };
    let header = branch_header(&header_line, source_path, generation, target_session_id)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建分支会话目录失败: {e}"))?;
    // Only a successful create_new gives us a transcript to roll back. A
    // concurrent creator may already own the same name, even after read_dir.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)
        .map_err(|error| {
            let _ = std::fs::remove_dir(&dir);
            format!("创建分支转录本失败: {error}")
        })?;
    if let Err(error) = write_frames(file, &header, lines, keep_records) {
        cleanup_half_written(&dir, &dest);
        return Err(error);
    }
    Ok(dest)
}

fn branch_header(
    header_line: &str,
    source_path: &Path,
    generation: u32,
    target_session_id: &str,
) -> Result<String, String> {
    let mut header = super::fork::parse_json_line(header_line)
        .ok_or_else(|| "源转录本首行不是合法 JSON（dsh header）".to_string())?;
    let header_version = header
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    if header_version != Some(generation) {
        // 名字与 header 不一致时**拒绝**：两个都是事实来源，猜错一个就会写出一个
        // 宿主读不了（或应用扫不到）的分支。
        return Err(format!(
            "dsh 转录本的世代号与 header 的 version 不一致（文件名 v{generation} / header {header_version:?}）: {}",
            source_path.display()
        ));
    }
    let new_session_id = branch_session_id(target_session_id);
    if !rewrite_identity(&mut header, &new_session_id) {
        return Err("源转录本首行不是 dsh 会话 header（type=session）".into());
    }
    serde_json::to_string(&header).map_err(|e| format!("序列化 dsh header 失败: {e}"))
}

fn write_frames(
    mut file: std::fs::File,
    header: &str,
    lines: impl Iterator<Item = std::io::Result<String>>,
    keep_records: usize,
) -> Result<(), String> {
    // 压缩级别 0（zstd 的 "default"）：这里只是转发一份已经压过的转录本，
    // 不值得为体积再做取舍。
    // ⚠️ **第一帧必须恰好只是一行 header**。host 会校验这一点，不满足时
    // `session/create` 直接拒绝：
    //   "corrupt Zstandard session log: first frame is not exactly one header line"
    // 把整份日志写成**一帧**同样会让 host 读不了这条分支
    // （`inheritedEventCount` 记成 0、模型看不到继承的对话）。
    // 所以 header 单独占一帧、写完立刻关帧；其余行从**第二帧**开始。
    {
        let mut header_frame = zstd::stream::write::Encoder::new(&mut file, 0)
            .map_err(|e| format!("初始化 zstd 编码器失败: {e}"))?;
        header_frame
            .write_all(header.as_bytes())
            .and_then(|_| header_frame.write_all(b"\n"))
            .map_err(|e| format!("写入分支转录本失败: {e}"))?;
        header_frame
            .finish()
            .map_err(|e| format!("刷新分支转录本失败: {e}"))?;
    }
    // 逐行搬，**不挑行**：辅助记录（`turn/start`、`step/*`、`tool/*`）也要搬，
    // 否则分支里的一轮没有边界标记，切点与宿主回读都会错。
    //
    // `keep_records` 数是"保留源文件前多少**行**"（header 算第 1 行），与
    // `keep_count` 返回的 `turn/end` 原始行号 + 1 同一口径，也与明文那条复制路径
    // （`copy_plain_jsonl_prefix` 的 `index >= keep_records`）一致。
    //
    // ⚠️ 曾经这里按"写出去的非空行"计数（`written`），而 `keep_count` 给的是**原始
    // 行号**（含空行）：源流里只要有一个空行，两个口径就差 1，复制会越过切点往后
    // 多带几行。现在统一成按**源行号**截断，空行仍然跳过不写（zstd 流里空行没有
    // 意义），但不再影响"截到哪一行"。
    //
    // 第二帧**按需创建**：只保留 header（`keep_records == 1`）时不该多写一个空帧。
    let mut rest: Option<zstd::stream::write::Encoder<&mut std::fs::File>> = None;
    for (offset, line) in lines.enumerate() {
        // `lines` 已经消费掉 header（源文件第 0 行），所以 `offset + 1` 就是源行号。
        if offset + 1 >= keep_records {
            break;
        }
        let line = line.map_err(|e| format!("读取源转录本失败: {e}"))?;
        if line.trim().is_empty() {
            continue;
        }
        if rest.is_none() {
            rest = Some(
                zstd::stream::write::Encoder::new(&mut file, 0)
                    .map_err(|e| format!("初始化 zstd 编码器失败: {e}"))?,
            );
        }
        let frame = rest.as_mut().expect("刚创建过");
        frame
            .write_all(line.as_bytes())
            .and_then(|_| frame.write_all(b"\n"))
            .map_err(|e| format!("写入分支转录本失败: {e}"))?;
    }
    if let Some(frame) = rest {
        frame
            .finish()
            .map_err(|e| format!("刷新分支转录本失败: {e}"))?;
    }
    Ok(())
}

/// 只撤销本次新建的转录本。目录仍为空才删除，保留并发落入的其他文件。
fn cleanup_half_written(dir: &Path, dest: &Path) {
    let _ = std::fs::remove_file(dest);
    let _ = std::fs::remove_dir(dir);
}

/// dsh 的身份改写：**只改首行 header 的 `id`**（目录名与它必须一致）。
///
/// 不动 `cwd`（理由见 `copy_prefix`）。返回"这行改过没有"：首行不是 `session`
/// header 时调用方要报错，而不是悄悄写一个没有身份的分支。
fn rewrite_identity(value: &mut serde_json::Value, new_session_id: &str) -> bool {
    let Some(object) = value.as_object_mut() else {
        return false;
    };
    if object.get("type").and_then(serde_json::Value::as_str) != Some("session") {
        return false;
    }
    object.insert(
        "id".to_string(),
        serde_json::Value::String(new_session_id.to_string()),
    );
    true
}

#[cfg(test)]
mod tests;
