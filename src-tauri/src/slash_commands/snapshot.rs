//! Claude 的 `/` 名单只用于冷启动。按工作区注册 ID 定位文件，另校验目录身份，
//! 不信任没有区分引擎和目录的 v1 快照。文件里不保存工作区明文路径。
//! 只有启动准备和菜单查询的 blocking 线程解析路径。stdout 只发布内存值。

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

const SNAPSHOT_VERSION: u32 = 2;
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_NAMES: usize = 8192;

#[derive(Deserialize, Serialize)]
struct SnapshotFile {
    version: u32,
    workspace: String,
    commands: Vec<String>,
}

// 与应用数据库同目录，自动跟随便携数据目录，隔离不同的应用 home。
fn snapshot_path(conn: &rusqlite::Connection, id: &str) -> Option<PathBuf> {
    let home = Path::new(conn.path()?).parent()?;
    Some(
        home.join("slash-commands")
            .join(format!("{:x}.json", Sha256::digest(id.as_bytes()))),
    )
}

// 同一路径被另一个项目替换时，旧工作区的 ID 可能还在数据库里。
// Unix 用设备号和 inode，Windows 用目录创建时间。目录内容变化不会改变这些值。
fn directory_hash(root: &Path) -> Option<Sha256> {
    let meta = root.metadata().ok()?;
    if !meta.is_dir() {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(root.as_os_str().as_encoded_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.update(meta.dev().to_le_bytes());
        hash.update(meta.ino().to_le_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        hash.update(meta.creation_time().to_le_bytes());
    }
    Some(hash)
}

fn read(path: &Path, workspace: &str) -> Option<Vec<String>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut raw = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut raw).ok()?;
    if raw.len() as u64 > MAX_BYTES {
        return None;
    }
    let file: SnapshotFile = serde_json::from_slice(&raw).ok()?;
    (file.version == SNAPSHOT_VERSION
        && file.workspace == workspace
        && file.commands.len() <= MAX_NAMES)
        .then_some(file.commands)
}

/// Ok(false) 是已经一致，Err 才需要下次重试。明确的空数组也必须覆盖旧名单。
fn store(path: &Path, workspace: &str, commands: &[String]) -> Result<bool, String> {
    if read(path, workspace).as_deref() == Some(commands) {
        return Ok(false);
    }
    let file = SnapshotFile {
        version: SNAPSHOT_VERSION,
        workspace: workspace.to_string(),
        commands: commands.to_vec(),
    };
    let content = serde_json::to_string(&file).map_err(|e| e.to_string())?;
    if content.len() as u64 > MAX_BYTES {
        return Err("snapshot too large".into());
    }
    fs::create_dir_all(path.parent().ok_or("missing snapshot directory")?)
        .map_err(|e| e.to_string())?;
    crate::settings::atomic_replace(path, &content)?;
    Ok(true)
}

#[derive(Default)]
struct State {
    // None = 还没有读到名单，Some([]) = CLI 明确禁用。
    names: Option<Arc<Vec<String>>>,
    saved: bool,
    writing: bool,
    retired: bool,
}

pub(crate) struct Catalog {
    path: PathBuf,
    identity: String,
    state: Mutex<State>,
    // 同一注册 ID 的写、删除和退出 flush 串行。永不在 state 锁内等文件 I/O。
    io: Arc<Mutex<()>>,
}

static CATALOGS: LazyLock<Mutex<HashMap<PathBuf, Arc<Catalog>>>> = LazyLock::new(Default::default);

/// 启动时捕获句柄。工作区被移除或替换后，旧进程的迟到事件不能重新注册它。
pub(crate) fn open(db: &crate::db::Db, path: &str, root: &Path) -> Option<Arc<Catalog>> {
    let mut hash = directory_hash(root)?;
    // 在释放读连接前登记句柄。删除提交后也通过同一连接定位文件，
    // 因此已读到旧注册记录的查询不会在 forget 之后重新登记。
    let conn = db.read();
    let (id, meta): (String, Option<String>) = conn
        .query_row(
            "SELECT id, meta FROM workspaces WHERE path IN (?1, ?2) ORDER BY path = ?1 DESC LIMIT 1",
            rusqlite::params![path, root.to_str()?],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()?;
    if crate::db::remote_workspace_meta(meta.as_deref()) {
        return None;
    }
    let file = snapshot_path(&conn, &id)?;
    hash.update(id.as_bytes());
    let identity = format!("{:x}", hash.finalize());
    let mut catalogs = CATALOGS.lock();
    let io = if let Some(previous) = catalogs.get(&file) {
        if previous.identity == identity {
            return Some(Arc::clone(previous));
        }
        previous.state.lock().retired = true;
        Arc::clone(&previous.io)
    } else {
        Arc::default()
    };
    let catalog = Arc::new(Catalog {
        path: file.clone(),
        identity,
        state: Mutex::default(),
        io,
    });
    catalogs.insert(file, Arc::clone(&catalog));
    Some(catalog)
}

impl Catalog {
    pub(crate) fn names(&self) -> Vec<String> {
        let state = self.state.lock();
        if state.retired {
            return Vec::new();
        }
        if let Some(names) = state.names.clone() {
            drop(state);
            return names.as_ref().clone();
        }
        drop(state);
        let restored = read(&self.path, &self.identity);
        self.finish_restore(restored)
    }

    fn finish_restore(&self, restored: Option<Vec<String>>) -> Vec<String> {
        let mut state = self.state.lock();
        if state.retired {
            return Vec::new();
        }
        // 即使读盘失败也要再查一次，读盘期间到达的 init 优先。
        if state.names.is_none() {
            state.names = restored.map(Arc::new);
            state.saved = state.names.is_some();
        }
        state.names.as_deref().cloned().unwrap_or_default()
    }

    pub(crate) fn record(self: &Arc<Self>, commands: Vec<String>) {
        if commands.len() > MAX_NAMES
            || commands.iter().map(String::len).sum::<usize>() > MAX_BYTES as usize
        {
            return;
        }
        let mut state = self.state.lock();
        if state.retired || (state.saved && state.names.as_deref() == Some(&commands)) {
            return;
        }
        state.names = Some(Arc::new(commands));
        state.saved = false;
        if !state.writing {
            state.writing = true;
            let catalog = Arc::clone(self);
            tauri::async_runtime::spawn_blocking(move || catalog.persist());
        }
    }

    pub(crate) fn persist(&self) {
        let _io = self.io.lock();
        loop {
            let names = {
                let state = self.state.lock();
                if state.retired || !state.writing {
                    return;
                }
                Arc::clone(state.names.as_ref().expect("pending write has names"))
            };
            let result = store(&self.path, &self.identity, &names);
            if result.is_err() {
                eprintln!("[slash] snapshot write failed, will retry on next init");
            }
            let mut state = self.state.lock();
            // 写入期间收到新 init，只继续写最新值，旧写入不能标记新值已保存。
            if state
                .names
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &names))
            {
                state.saved = result.is_ok();
                state.writing = false;
                return;
            }
        }
    }
}

pub(crate) fn forget(db: &crate::db::Db, id: &str) {
    let Some(path) = snapshot_path(&db.read(), id) else {
        return;
    };
    let catalog = CATALOGS.lock().remove(&path);
    if let Some(catalog) = &catalog {
        catalog.state.lock().retired = true;
    }
    let _io = catalog.as_ref().map(|catalog| catalog.io.lock());
    if let Err(error) = fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            eprintln!("[slash] failed to remove snapshot: {:?}", error.kind());
        }
    }
}

pub(crate) fn flush() {
    let catalogs: Vec<_> = CATALOGS.lock().values().cloned().collect();
    for catalog in catalogs {
        catalog.persist();
    }
}

#[cfg(test)]
mod tests;
