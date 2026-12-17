//! 冷启动用的 `/` 补全名单快照。
//!
//! Claude CLI 在 `system/init` 里上报 `slash_commands`（内置命令、已启用插件
//! 的命令/技能、MCP prompts）。这份名单原本只活在引擎进程里：应用重启后、
//! 或该工作区还没跑过会话时，`/` 面板读到的是空表——用户行首敲 `/lo` 看不到
//! `/loop`（issue #1568 的复现步骤）。这里把最后一次上报按工作区落盘，只作
//! 冷启动兜底；下一次会话 init 一到就覆盖它（`slash_commands::merge_catalog`
//! 的磁盘优先与去重规则不变）。
//!
//! 读取路径一律静默降级：文件缺失、损坏、版本不符、工作区不符都当"没有"，
//! 绝不影响磁盘命令与技能这两类来源。写盘失败同理——内存名单照常可用。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// 文件结构版本：读取时版本不符当"没有"，不做兼容猜测；以后迁移只需抬版本
/// 并在 `read` 里加分支。
const SNAPSHOT_VERSION: u32 = 1;

#[derive(Deserialize, Serialize)]
struct SnapshotFile {
    version: u32,
    /// 工作区根（规范化后的绝对路径）。文件名是它的哈希，读回时必须与当前
    /// 根一致才采信，避免撞车或工作区改名后串到别的会话名单。
    workspace: String,
    commands: Vec<String>,
}

/// 快照目录：应用 home 下（`~/.ccgui-next/slash-commands/`），不走授权流程。
pub(super) fn dir() -> PathBuf {
    crate::paths::app_home().join("slash-commands")
}

/// 一个工作区一个文件：sha256(规范化工作区路径) 的十六进制。路径本身不进
/// 文件名（Windows 不允许反斜杠、长路径也难用作文件名）。
pub(super) fn snapshot_path(dir: &Path, workspace: &str) -> PathBuf {
    let digest = Sha256::digest(workspace.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    dir.join(format!("{hex}.json"))
}

fn read(dir: &Path, workspace: &str) -> Option<SnapshotFile> {
    let raw = std::fs::read_to_string(snapshot_path(dir, workspace)).ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    let file: SnapshotFile = serde_json::from_str(&raw).ok()?;
    if file.version != SNAPSHOT_VERSION || file.workspace != workspace {
        return None;
    }
    Some(file)
}

/// 恢复的名单；任何异常一律返回空表（调用方按"没有历史名单"处理）。
pub(super) fn load(dir: &Path, workspace: &str) -> Vec<String> {
    read(dir, workspace)
        .map(|file| file.commands)
        .unwrap_or_default()
}

/// 名单有变化才落盘；返回是否真的写了。空名单不落盘（旧文件保留），
/// 因为 init 报空只是"这次没上报"，不该抹掉上次可用的名单。
pub(super) fn store(dir: &Path, workspace: &str, commands: &[String]) -> bool {
    if commands.is_empty() {
        return false;
    }
    if read(dir, workspace)
        .map(|file| file.commands == commands)
        .unwrap_or(false)
    {
        return false;
    }
    let file = SnapshotFile {
        version: SNAPSHOT_VERSION,
        workspace: workspace.to_string(),
        commands: commands.to_vec(),
    };
    let Ok(content) = serde_json::to_string(&file) else {
        return false;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    // 写临时文件再 rename：半文件不会被下次读取当成名单。
    crate::settings::atomic_replace(&snapshot_path(dir, workspace), &content).is_ok()
}
