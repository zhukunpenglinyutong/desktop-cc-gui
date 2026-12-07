//! 每轮文件快照：撤回 / 编辑功能的后盾。
//!
//! **轮次身份复用 Fork 机制已有的判据**（`engine::fork::ForkAnchor`：该轮
//! 用户消息文本的 sha256 + 同文本的尾序号），不新发明一套——`fork/anchor.rs`
//! 已经说明了为什么不能信任前端本地累加的 seq。快照只认这个身份，不关心
//! 具体是哪个引擎、哪种工具改的文件：纯按工作区文件系统走。
//!
//! 设计：每轮消息发出前拍一次 `before` 快照、这一轮结束时拍一次 `after`
//! 快照，都是整个工作区的内容寻址清单（路径 → sha256，内容本身去重存入
//! 本地对象库，没变化的文件只是再算一次哈希、不重复落盘）。撤回时拿
//! `after` 快照跟“现在的文件”比对：一致，说明这是这一轮 AI 留下的产物、
//! 之后没人碰过，才安全还原成 `before`；不一致（后续轮次或用户手动改过）
//! 就跳过，报告冲突，绝不覆盖用户之后的修改——这是产品决策，不是技术限制
//! （参见对话记录：用户明确要求“手动小调参之后默认保留，不强行覆盖”）。
//!
//! 为什么不能按“每次工具调用”这么精细的粒度：`PreToolUse` 一类的钩子只在
//! Claude Code 等的完整交互式产品里才会触发，headless `-p` 协议模式下
//! （desktop-cc-gui 对接 Claude 的方式）官方自己确认不会跑；但宿主本身就在
//! 本机、对工作区有直接文件系统访问权，不需要依赖 CLI 的任何信号——只是
//! 粒度退到“整轮”，撤不到“轮内第二次写之前”，这跟 Fork 本身的锚点粒度
//! 一致，不算倒退。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::fork::ForkAnchor;

/// 一份快照：相对路径（统一 "/" 分隔）→ 内容 sha256 或不可读标记。
pub type Manifest = BTreeMap<String, String>;

pub(crate) const PHASE_BEFORE: &str = "before";
pub(crate) const PHASE_AFTER: &str = "after";

/// 扫描上限，跟 `files.rs` 的 `MAX_INDEX_ENTRIES`、fork 的
/// `MAX_FORK_SOURCE_BYTES` 同一量级：超过就不拍这一轮的快照（返回
/// `Ok(None)`），前端据此提示“工作区过大，这一轮暂不支持撤回”，而不是让
/// 扫描卡死或把磁盘写满。
const MAX_SNAPSHOT_ENTRIES: usize = 20_000;
/// 大文件保留路径标记，避免文件后来变小时被误判为本轮新建。
const MAX_SNAPSHOT_FILE_BYTES: u64 = 8 * 1024 * 1024;
const UNAVAILABLE: &str = "unavailable";

/// 内容寻址对象库目录：`<app_home>/snapshots/blobs/<hash 前两位>/<完整 hash>`。
fn blob_store_dir() -> PathBuf {
    crate::paths::app_home().join("snapshots").join("blobs")
}

fn blob_path(hash: &str) -> PathBuf {
    let prefix = &hash[..hash.len().min(2)];
    blob_store_dir().join(prefix).join(hash)
}

/// 按内容寻址写入对象库；已存在就跳过——这正是去重发生的地方。先写临时
/// 文件再改名，避免并发/崩溃时留下半截文件被当成合法内容读回。
fn write_blob(hash: &str, content: &[u8]) -> std::io::Result<()> {
    let path = blob_path(hash);
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, content)?;
    match std::fs::rename(&tmp, &path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&tmp);
            if path.is_file() { Ok(()) } else { Err(error) }
        }
    }
}

fn read_blob(hash: &str) -> std::io::Result<Vec<u8>> {
    std::fs::read(blob_path(hash))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// 工作区根目录下的路径 → 统一 "/" 分隔的相对路径字符串，作为清单的 key。
/// 根目录本身（空相对路径）不计入清单。
fn relative_slash(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let s = rel.to_string_lossy().replace('\\', "/");
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// 扫描整个工作区生成一份内容寻址清单。复用 `files.rs` 的
/// `list_file_index_blocking` 同一套忽略规则（gitignore 感知 +
/// node_modules/target 硬排除），不另起一份判据,两处分叉不同的忽略规则
/// 只会让用户看见"这个文件为什么被快照了/没被快照"却查不到理由。
///
/// 超出条目上限直接整体放弃（`Ok(None)`）而不是截断清单：截断会让超限
/// 之外的文件在清单里"看起来不存在"，还原时会被当成"这一轮创建、现在要
/// 删掉"——把超限当成不支持，比超限当成需要删除安全得多。
pub(crate) fn capture_snapshot(workspace_path: &Path) -> Result<Option<Manifest>, String> {
    if !workspace_path.is_dir() {
        return Err(format!("workspace not found: {}", workspace_path.display()));
    }
    let walker = ignore::WalkBuilder::new(workspace_path)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|e| {
            if !e.file_type().is_some_and(|t| t.is_dir()) {
                return true;
            }
            e.file_name() != "node_modules" && e.file_name() != "target"
        })
        .build();

    let mut manifest = Manifest::new();
    for entry in walker {
        let Ok(entry) = entry else { continue };
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        if manifest.len() >= MAX_SNAPSHOT_ENTRIES {
            return Ok(None);
        }
        let path = entry.path();
        let Some(rel) = relative_slash(workspace_path, path) else { continue };
        let hash = read_snapshot_file(path).ok().and_then(|content| {
            let hash = sha256_hex(&content);
            write_blob(&hash, &content).ok().map(|_| hash)
        });
        manifest.insert(rel, hash.unwrap_or_else(|| UNAVAILABLE.into()));
    }
    Ok(Some(manifest))
}

fn read_snapshot_file(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)?;
    let mut content = Vec::new();
    if file.metadata()?.len() <= MAX_SNAPSHOT_FILE_BYTES {
        file.take(MAX_SNAPSHOT_FILE_BYTES + 1).read_to_end(&mut content)?;
        if content.len() as u64 <= MAX_SNAPSHOT_FILE_BYTES {
            return Ok(content);
        }
    }
    Err(std::io::Error::other("file exceeds snapshot size limit"))
}

/// 还原一个路径的结果：便于调用方汇总报告，而不是只给一个总的成功/失败。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RestoreOutcome {
    /// 已还原（包括"还原成删除"的情况：这一轮创建的文件被移除）。
    Reverted,
    /// 现在的文件跟这一轮结束时记录的不一致（后续被改过），跳过未动。
    Conflict,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoReport {
    pub reverted: Vec<String>,
    pub conflicts: Vec<String>,
}

/// 按 `before`/`after` 两份清单还原工作区。
///
/// 五种落点（按"这个路径在 before/after 里有没有记录"分类，而不是只看
/// "现在存在不存在"——两份清单都缺失 vs. 只在一份里缺失,含义完全不同）：
///
/// - 两份都没有这个路径：这一轮完全没碰过它（或者一直超限被跳过），
///   永不触碰。
/// - 两份都有且哈希相同：这一轮也没碰过它（内容从头到尾没变）——不能
///   当成"安全还原"去重写一遍同样的内容再计进 reverted，那是把"什么都
///   没发生"误报成"改动过"（CI 跑出来的真实回归，见下方同名测试）。
/// - 只在 before 里有（after 没有）：可能是"这一轮删掉了它"，也可能是
///   "这一轮把它改大超过了快照上限,after 跳过了它但它还在"——这两种解释
///   互相矛盾,不能瞎猜。磁盘上这个路径**确实不存在**才采信"删掉了"的
///   解释,安全还原回 before 的内容；磁盘上**还在**就是无法判断的歧义，
///   报冲突,不碰它。
/// - 只在 after 里有（before 没有）：这一轮创建的。当前内容跟 after 记录
///   的一致才安全还原成"删除"；不一致（被后续动过）报冲突。
/// - 两份都有且哈希不同：标准情形，当前内容跟 after 记录一致才安全还原成 before
///   的内容；不一致报冲突。
pub(crate) fn restore_manifest(
    workspace_path: &Path,
    before: &Manifest,
    after: &Manifest,
) -> UndoReport {
    let mut reverted = Vec::new();
    let mut conflicts = Vec::new();
    let mut paths: Vec<&String> = before.keys().chain(after.keys()).collect();
    paths.sort();
    paths.dedup();

    for rel in paths {
        let target = workspace_path.join(rel);
        let before_hash = before.get(rel);
        let after_hash = after.get(rel);
        // 两头哈希一致：这一轮根本没碰过这个路径（CI 跑出来的真实回归：
        // 漏了这一支,原来会把它当成"安全还原"重新写一遍同样的内容,
        // 还计进 reverted——对一个这一轮完全没动过的文件,正确动作是
        // 什么都不做,不是"改"也不是"冲突"）。
        if before_hash == after_hash {
            continue;
        }
        if [before_hash, after_hash].into_iter().flatten().any(|hash| hash == UNAVAILABLE)
            || !safe_restore_target(workspace_path, Path::new(rel))
        {
            conflicts.push(rel.clone());
            continue;
        }
        let current_hash = after_hash.and_then(|_| read_snapshot_file(&target).ok().map(|bytes| sha256_hex(&bytes)));

        let safe_to_revert = match (before_hash, after_hash) {
            (Some(_), None) => target.exists().not_(),
            (_, Some(expected)) => current_hash.as_deref() == Some(expected.as_str()),
            (None, None) => unreachable!("before_hash == after_hash handled above"),
        };

        if !safe_to_revert {
            conflicts.push(rel.clone());
            continue;
        }

        match before_hash {
            Some(hash) => match read_blob(hash).and_then(|content| write_file_creating_dirs(&target, &content)) {
                Ok(()) => reverted.push(rel.clone()),
                Err(_) => conflicts.push(rel.clone()),
            },
            None => {
                // 这一轮创建的文件：还原 = 删除。文件已经不存在也算成功
                // （幂等，避免把"已经手动删过"报成失败）。
                match std::fs::remove_file(&target) {
                    Ok(()) => reverted.push(rel.clone()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => reverted.push(rel.clone()),
                    Err(_) => conflicts.push(rel.clone()),
                }
            }
        }
    }

    UndoReport { reverted, conflicts }
}

fn safe_restore_target(root: &Path, relative: &Path) -> bool {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(part) = component else { return false; };
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return false;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if metadata.file_attributes() & 0x400 != 0 {
                        return false;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    true
}

/// `bool::not()` 的小写法，避免在 match 分支里写 `!target.exists()` 时跟
/// `Option` 解构的括号绕在一起不好读。
trait NotExt {
    fn not_(self) -> bool;
}
impl NotExt for bool {
    fn not_(self) -> bool {
        !self
    }
}

fn write_file_creating_dirs(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content)
}

/// `ForkAnchor` 归约成 SQL 查找用的复合键：文本哈希 + 尾序号（`None` 按
/// 0 处理，跟 `tail_occurrence` 的"0 = 最新一次"约定一致）。
pub(crate) fn anchor_key(anchor: &ForkAnchor) -> (String, i64) {
    (
        anchor.user_text_sha256.to_ascii_lowercase(),
        anchor.tail_occurrence.unwrap_or(0) as i64,
    )
}

/// 一个 `(engine, session_id)` 的 SQL 存取层：复用 fork 的 db 连接约定
/// （`conn.execute`/`query_row`，同一把全局 `db.0.lock()`）。
mod store {
    use super::{Manifest, PHASE_AFTER, PHASE_BEFORE};
    use rusqlite::{params, OptionalExtension};

    fn now_millis() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    pub(crate) fn migrate(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS turn_snapshots(
                engine TEXT NOT NULL,
                session_id TEXT NOT NULL,
                anchor_hash TEXT NOT NULL,
                anchor_tail INTEGER NOT NULL,
                phase TEXT NOT NULL,
                manifest_json TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                PRIMARY KEY(engine, session_id, anchor_hash, anchor_tail, phase)
            );",
        )
    }

    pub(crate) fn save(
        conn: &rusqlite::Connection,
        engine: &str,
        session_id: &str,
        anchor_hash: &str,
        anchor_tail: i64,
        phase: &str,
        manifest: Option<&Manifest>,
    ) -> rusqlite::Result<()> {
        let json = serde_json::to_string(&manifest).unwrap_or_default();
        let now = now_millis();
        conn.execute(
            "INSERT OR REPLACE INTO turn_snapshots
                (engine, session_id, anchor_hash, anchor_tail, phase, manifest_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![engine, session_id, anchor_hash, anchor_tail, phase, json, now],
        )?;
        Ok(())
    }

    pub(super) fn finish_run(
        conn: &mut rusqlite::Connection,
        engine: &str,
        session_id: &str,
        draft_id: &str,
        hash: &str,
        after: Option<&Manifest>,
    ) -> rusqlite::Result<()> {
        let tx = conn.transaction()?;
        let before = load_before(&tx, engine, draft_id, hash, 0)?;
        let deleted = tx.execute(
            "DELETE FROM turn_snapshots WHERE engine=?1 AND session_id=?2 AND anchor_hash=?3",
            params![engine, draft_id, hash],
        )?;
        if deleted == 0 {
            return Ok(());
        }
        // Shift both halves of repeated prompts without colliding on the primary key.
        for expression in ["-anchor_tail - 1", "-anchor_tail"] {
            tx.execute(
                &format!("UPDATE turn_snapshots SET anchor_tail = {expression}
                          WHERE engine=?1 AND session_id=?2 AND anchor_hash=?3"),
                params![engine, session_id, hash],
            )?;
        }
        save(&tx, engine, session_id, hash, 0, PHASE_BEFORE, before.as_ref())?;
        save(&tx, engine, session_id, hash, 0, PHASE_AFTER, after)?;
        tx.commit()
    }

    fn load(
        conn: &rusqlite::Connection,
        engine: &str,
        session_id: &str,
        anchor_hash: &str,
        anchor_tail: i64,
        phase: &str,
    ) -> rusqlite::Result<Option<Manifest>> {
        conn.query_row(
            "SELECT manifest_json FROM turn_snapshots
             WHERE engine = ?1 AND session_id = ?2 AND anchor_hash = ?3
               AND anchor_tail = ?4 AND phase = ?5",
            params![engine, session_id, anchor_hash, anchor_tail, phase],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map(|json| json.and_then(|text| serde_json::from_str(&text).ok()))
    }

    pub(crate) fn load_before(
        conn: &rusqlite::Connection,
        engine: &str,
        session_id: &str,
        anchor_hash: &str,
        anchor_tail: i64,
    ) -> rusqlite::Result<Option<Manifest>> {
        load(conn, engine, session_id, anchor_hash, anchor_tail, PHASE_BEFORE)
    }

    pub(crate) fn load_after(
        conn: &rusqlite::Connection,
        engine: &str,
        session_id: &str,
        anchor_hash: &str,
        anchor_tail: i64,
    ) -> rusqlite::Result<Option<Manifest>> {
        load(conn, engine, session_id, anchor_hash, anchor_tail, PHASE_AFTER)
    }

    pub(super) fn has_hash(
        conn: &rusqlite::Connection,
        engine: &str,
        session_id: &str,
        hash: &str,
    ) -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM turn_snapshots
             WHERE engine=?1 AND session_id=?2 AND anchor_hash=?3)",
            params![engine, session_id, hash],
            |row| row.get(0),
        )
    }
}

fn local_workspace(db: &crate::db::Db, workspace: &str) -> Result<PathBuf, String> {
    if super::wsl_transport::transport_for_workspace(db, workspace).is_some() {
        return Err("snapshots require a local workspace".into());
    }
    let root = Path::new(workspace);
    if !root.is_absolute() {
        return Err("snapshot workspace must be absolute".into());
    }
    let root = root.canonicalize().map_err(|error| error.to_string())?;
    if !db.workspace_paths()?.iter().any(|path| {
        Path::new(path).canonicalize().is_ok_and(|registered| root.starts_with(registered))
    }) {
        return Err("snapshot workspace is not registered".into());
    }
    Ok(root)
}

fn scoped_snapshot_id(root: &Path, session_id: &str) -> String {
    let scope = sha256_hex(root.as_os_str().as_encoded_bytes());
    format!("ccgui-snapshot:{scope}:{session_id}")
}

/// A run starts before a CLI session id exists. Bind both halves to that
/// session when the turn settles, shifting duplicate prompts in one transaction.
#[tauri::command]
pub async fn capture_turn_snapshot(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: Option<String>,
    workspace_path: String,
    anchor: ForkAnchor,
    phase: String,
    run_id: Option<String>,
) -> Result<bool, String> {
    let db = std::sync::Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let root = local_workspace(&db, &workspace_path)?;
        let manifest = capture_snapshot(&root);
        let captured = manifest.as_ref().ok().and_then(Option::as_ref);
        let (hash, tail) = anchor_key(&anchor);
        let phase = if phase == PHASE_AFTER { PHASE_AFTER } else { PHASE_BEFORE };
        let mut conn = db.0.lock();
        store::migrate(&conn).map_err(|e| e.to_string())?;
        let draft_id = run_id.map(|id| scoped_snapshot_id(&root, &format!("run:{id}")));
        let session_id = session_id.map(|id| scoped_snapshot_id(&root, &id));
        match (phase, draft_id.as_deref(), session_id.as_deref()) {
            (PHASE_BEFORE, Some(draft), _) => store::save(&conn, &engine, draft, &hash, 0, phase, captured),
            (PHASE_AFTER, Some(draft), Some(session)) => store::finish_run(&mut conn, &engine, session, draft, &hash, captured),
            (_, None, Some(session)) => store::save(&conn, &engine, session, &hash, tail, phase, captured),
            _ => return Err("snapshot session id is missing".into()),
        }
        .map_err(|e| e.to_string())?;
        manifest.map(|value| value.is_some())
    })
    .await
    .map_err(|e| format!("快照任务异常结束: {e}"))?
}

/// 撤回文件:比对 `before`/`after` 两份快照还原工作区,**不碰会话转录本**
/// ——转录本的截断/落地复用既有的 `fork_session`,前端自己依次调用两个
/// 命令并决定顺序(先 fork 再还原文件,这样 fork 失败时用户的文件还没被
/// 动过)。
#[tauri::command]
pub async fn restore_turn_files(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    workspace_path: String,
    anchor: ForkAnchor,
) -> Result<UndoReport, String> {
    let db = std::sync::Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let root = local_workspace(&db, &workspace_path)?;
        let (hash, tail) = anchor_key(&anchor);
        let conn = db.0.lock();
        store::migrate(&conn).map_err(|e| e.to_string())?;
        let scoped = scoped_snapshot_id(&root, &session_id);
        let mut before = store::load_before(&conn, &engine, &scoped, &hash, tail).map_err(|error| error.to_string())?;
        let mut after = store::load_after(&conn, &engine, &scoped, &hash, tail).map_err(|error| error.to_string())?;
        if before.is_none() && after.is_none() && !store::has_hash(&conn, &engine, &scoped, &hash).map_err(|error| error.to_string())? {
            use rusqlite::OptionalExtension as _;
            let saved_workspace = conn.query_row(
                "SELECT workspace_path FROM sessions WHERE engine=?1 AND session_id=?2",
                rusqlite::params![&engine, &session_id],
                |row| row.get::<_, String>(0),
            ).optional().map_err(|error| error.to_string())?;
            if saved_workspace.is_some_and(|path| Path::new(&path).canonicalize().is_ok_and(|path| path == root)) {
                before = store::load_before(&conn, &engine, &session_id, &hash, tail).map_err(|error| error.to_string())?;
                after = store::load_after(&conn, &engine, &session_id, &hash, tail).map_err(|error| error.to_string())?;
            }
        }
        let before = before
            .ok_or_else(|| "这一轮没有记录快照,无法撤回(可能是这个功能上线前发的消息,或工作区当时太大)".to_string())?;
        let after = after
            .ok_or_else(|| "这一轮还没有结束时的快照,无法确认文件是否安全,暂不支持撤回".to_string())?;
        drop(conn);
        Ok(restore_manifest(&root, &before, &after))
    })
    .await
    .map_err(|e| format!("撤回任务异常结束: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_run_snapshots_bind_to_the_cli_session_and_keep_repeated_turns() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        store::migrate(&conn).unwrap();
        let before = Manifest::from([("a.txt".into(), "first".into())]);
        let after = Manifest::from([("a.txt".into(), "second".into())]);
        store::save(&conn, "kimi", "draft1", "hash", 0, PHASE_BEFORE, Some(&before)).unwrap();
        store::finish_run(&mut conn, "kimi", "native-id", "draft1", "hash", Some(&after)).unwrap();
        store::save(&conn, "kimi", "draft2", "hash", 0, PHASE_BEFORE, Some(&after)).unwrap();
        store::finish_run(&mut conn, "kimi", "native-id", "draft2", "hash", None).unwrap();
        store::finish_run(&mut conn, "kimi", "native-id", "draft2", "hash", None).unwrap();
        assert_eq!(store::load_before(&conn, "kimi", "native-id", "hash", 1).unwrap(), Some(before));
        assert_eq!(store::load_after(&conn, "kimi", "native-id", "hash", 1).unwrap(), Some(after.clone()));
        assert_eq!(store::load_before(&conn, "kimi", "native-id", "hash", 0).unwrap(), Some(after));
        assert_eq!(store::load_after(&conn, "kimi", "native-id", "hash", 0).unwrap(), None);
        assert_eq!(store::load_before(&conn, "kimi", "draft1", "hash", 0).unwrap(), None);
    }

    #[test]
    fn a_file_that_shrunk_after_being_too_large_is_not_treated_as_new() {
        let home = ScratchHome::new("shrunk-home");
        let workspace = home._dir.0.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let file = workspace.join("large.bin");
        std::fs::File::create(&file).unwrap().set_len(MAX_SNAPSHOT_FILE_BYTES + 1).unwrap();
        let before = capture_snapshot(&workspace).unwrap().unwrap();
        assert_eq!(before["large.bin"], UNAVAILABLE);
        std::fs::write(&file, "now small").unwrap();
        let after = capture_snapshot(&workspace).unwrap().unwrap();
        let report = restore_manifest(&workspace, &before, &after);
        assert_eq!(report.conflicts, ["large.bin"]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "now small");
    }

    struct Scratch(PathBuf);
    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("ccgui-snapshot-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `capture_snapshot`/`write_blob` 落在全局 `app_home()`（内容寻址对象
    /// 库），必须每个用例各自重定向，否则会写进运行测试那台机器**真实**的
    /// `~/.ccgui-next`；复用 `paths.rs` 给所有 HOME 相关测试准备的同一把
    /// 进程级锁 + 同一种 `HOME` 环境变量重定向（`home_dir()` 的
    /// `cfg(test)` 分支专为此而设，`bots.rs`/`paths.rs` 等测试已经在用）。
    struct ScratchHome {
        _dir: Scratch,
        previous: Option<std::ffi::OsString>,
        _guard: parking_lot::MutexGuard<'static, ()>,
    }
    impl ScratchHome {
        fn new(name: &str) -> Self {
            let guard = crate::paths::HOME_ENV_LOCK.lock();
            let dir = Scratch::new(name);
            let previous = std::env::var_os("HOME");
            std::env::set_var("HOME", &dir.0);
            Self { _dir: dir, previous, _guard: guard }
        }
    }
    impl Drop for ScratchHome {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    #[test]
    fn capture_hashes_every_tracked_file() {
        let _home = ScratchHome::new("capture-hash");
        let ws = Scratch::new("capture-hash-ws");
        std::fs::write(ws.0.join("a.txt"), b"hello").unwrap();
        std::fs::create_dir_all(ws.0.join("src")).unwrap();
        std::fs::write(ws.0.join("src").join("b.txt"), b"world").unwrap();
        let manifest = capture_snapshot(&ws.0).unwrap().unwrap();
        assert_eq!(manifest.len(), 2);
        assert_eq!(manifest.get("a.txt"), Some(&sha256_hex(b"hello")));
        assert_eq!(manifest.get("src/b.txt"), Some(&sha256_hex(b"world")));
    }

    #[test]
    fn capture_skips_node_modules_and_target() {
        let _home = ScratchHome::new("capture-ignore");
        let ws = Scratch::new("capture-ignore-ws");
        std::fs::create_dir_all(ws.0.join("node_modules")).unwrap();
        std::fs::write(ws.0.join("node_modules").join("x.js"), b"x").unwrap();
        std::fs::create_dir_all(ws.0.join("target")).unwrap();
        std::fs::write(ws.0.join("target").join("y.bin"), b"y").unwrap();
        std::fs::write(ws.0.join("keep.txt"), b"keep").unwrap();
        let manifest = capture_snapshot(&ws.0).unwrap().unwrap();
        assert_eq!(manifest.len(), 1);
        assert!(manifest.contains_key("keep.txt"));
    }

    #[test]
    fn restore_reverts_an_edit_untouched_since() {
        let _home = ScratchHome::new("restore-edit");
        let ws = Scratch::new("restore-edit-ws");
        std::fs::write(ws.0.join("f.txt"), b"before").unwrap();
        let before = capture_snapshot(&ws.0).unwrap().unwrap();
        std::fs::write(ws.0.join("f.txt"), b"after").unwrap();
        let after = capture_snapshot(&ws.0).unwrap().unwrap();

        let report = restore_manifest(&ws.0, &before, &after);
        assert_eq!(report.reverted, vec!["f.txt".to_string()]);
        assert!(report.conflicts.is_empty());
        assert_eq!(std::fs::read(ws.0.join("f.txt")).unwrap(), b"before");
    }

    #[test]
    fn restore_skips_a_file_the_user_touched_after_the_turn() {
        let _home = ScratchHome::new("restore-conflict");
        let ws = Scratch::new("restore-conflict-ws");
        std::fs::write(ws.0.join("f.txt"), b"before").unwrap();
        let before = capture_snapshot(&ws.0).unwrap().unwrap();
        std::fs::write(ws.0.join("f.txt"), b"ai-wrote-this").unwrap();
        let after = capture_snapshot(&ws.0).unwrap().unwrap();
        // 用户在 AI 写完之后手动调了参数。
        std::fs::write(ws.0.join("f.txt"), b"user-tweaked-this").unwrap();

        let report = restore_manifest(&ws.0, &before, &after);
        assert!(report.reverted.is_empty());
        assert_eq!(report.conflicts, vec!["f.txt".to_string()]);
        // 用户的改动必须原样保留,不能被撤回覆盖。
        assert_eq!(
            std::fs::read(ws.0.join("f.txt")).unwrap(),
            b"user-tweaked-this"
        );
    }

    #[test]
    fn restore_recreates_a_file_the_turn_deleted() {
        let _home = ScratchHome::new("restore-delete");
        let ws = Scratch::new("restore-delete-ws");
        std::fs::write(ws.0.join("gone.txt"), b"will be deleted").unwrap();
        let before = capture_snapshot(&ws.0).unwrap().unwrap();
        std::fs::remove_file(ws.0.join("gone.txt")).unwrap();
        let after = capture_snapshot(&ws.0).unwrap().unwrap();

        let report = restore_manifest(&ws.0, &before, &after);
        assert_eq!(report.reverted, vec!["gone.txt".to_string()]);
        assert_eq!(
            std::fs::read(ws.0.join("gone.txt")).unwrap(),
            b"will be deleted"
        );
    }

    #[test]
    fn restore_removes_a_file_the_turn_created() {
        let _home = ScratchHome::new("restore-create");
        let ws = Scratch::new("restore-create-ws");
        let before = capture_snapshot(&ws.0).unwrap().unwrap();
        std::fs::write(ws.0.join("new.txt"), b"brand new").unwrap();
        let after = capture_snapshot(&ws.0).unwrap().unwrap();

        let report = restore_manifest(&ws.0, &before, &after);
        assert_eq!(report.reverted, vec!["new.txt".to_string()]);
        assert!(!ws.0.join("new.txt").exists());
    }

    #[test]
    fn restore_skips_a_turn_created_file_the_user_kept_editing() {
        let _home = ScratchHome::new("restore-create-conflict");
        let ws = Scratch::new("restore-create-conflict-ws");
        let before = capture_snapshot(&ws.0).unwrap().unwrap();
        std::fs::write(ws.0.join("new.txt"), b"brand new").unwrap();
        let after = capture_snapshot(&ws.0).unwrap().unwrap();
        std::fs::write(ws.0.join("new.txt"), b"user kept it and edited").unwrap();

        let report = restore_manifest(&ws.0, &before, &after);
        assert!(report.reverted.is_empty());
        assert_eq!(report.conflicts, vec!["new.txt".to_string()]);
        assert!(ws.0.join("new.txt").exists());
    }

    #[test]
    fn restore_ignores_paths_neither_manifest_ever_saw() {
        let _home = ScratchHome::new("restore-untouched");
        let ws = Scratch::new("restore-untouched-ws");
        std::fs::write(ws.0.join("untouched.txt"), b"never touched by this turn").unwrap();
        let before = capture_snapshot(&ws.0).unwrap().unwrap();
        let after = before.clone();
        // 两份清单其实指向同一份内容(这一轮完全没动任何文件);还原不该
        // 对任何路径产生动作。
        let report = restore_manifest(&ws.0, &before, &after);
        assert!(report.reverted.is_empty());
        assert!(report.conflicts.is_empty());
    }

    #[test]
    fn restore_treats_oversize_fallback_as_conflict_not_deletion() {
        // 模拟"文件在 before 里有记录,这一轮把它改大超过快照上限,
        // after 跳过了它但它其实还在磁盘上"——不能被误判成"删掉了"
        // 然后拿 before 内容覆盖回去。
        let _home = ScratchHome::new("restore-oversize");
        let ws = Scratch::new("restore-oversize-ws");
        std::fs::write(ws.0.join("grew.txt"), b"small").unwrap();
        let before = capture_snapshot(&ws.0).unwrap().unwrap();
        // 真实场景是文件被改到超过 MAX_SNAPSHOT_FILE_BYTES,after 清单
        // 跳过了它。模拟成一份空的 after 清单——"没有任何记录",而不是
        // 塞一个磁盘上并不存在的无关路径(那样会让该路径自己也被判成
        // 冲突,污染这条测试只想验证 grew.txt 一条路径的本意)。
        let after = Manifest::new();
        std::fs::write(ws.0.join("grew.txt"), b"now huge (simulated)").unwrap();

        let report = restore_manifest(&ws.0, &before, &after);
        assert_eq!(report.conflicts, vec!["grew.txt".to_string()]);
        assert!(report.reverted.is_empty());
        assert_eq!(
            std::fs::read(ws.0.join("grew.txt")).unwrap(),
            b"now huge (simulated)"
        );
    }

    #[test]
    fn anchor_key_normalizes_hash_case_and_defaults_tail() {
        let anchor = ForkAnchor {
            user_text_sha256: "ABCDEF".to_string(),
            seq_hint: None,
            tail_occurrence: None,
        };
        assert_eq!(anchor_key(&anchor), ("abcdef".to_string(), 0));
        let anchor_with_tail = ForkAnchor {
            user_text_sha256: "abcdef".to_string(),
            seq_hint: None,
            tail_occurrence: Some(2),
        };
        assert_eq!(anchor_key(&anchor_with_tail), ("abcdef".to_string(), 2));
    }
}
