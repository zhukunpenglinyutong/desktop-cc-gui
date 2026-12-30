use super::*;

// ==================== 计划文件白名单定位与读取 ====================

/// OMP 会话根目录候选（pi-utils/dirs.ts:567-574 getAgentDir、:871-874
/// getSessionsDir）：PI_CODING_AGENT_DIR 直接覆盖 agent 目录；默认布局下
/// XDG_DATA_HOME/omp 已存在时拍平 agent/ 前缀（dirs.ts:336-372）；
/// 否则 ~/.<PI_CONFIG_DIR=.omp>/agent/sessions。profile 布局
/// （profiles/<name>/agent）未覆盖——找不到即 fail-closed。
pub(super) fn omp_sessions_roots() -> Vec<PathBuf> {
    if let Some(agent_dir) = std::env::var("PI_CODING_AGENT_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        return vec![PathBuf::from(agent_dir).join("sessions")];
    }
    let mut roots = Vec::new();
    if let Some(xdg) = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        let flattened = PathBuf::from(xdg).join("omp");
        if flattened.is_dir() {
            roots.push(flattened.join("sessions"));
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let config = std::env::var("PI_CONFIG_DIR").unwrap_or_else(|_| ".omp".to_string());
        roots.push(
            PathBuf::from(home)
                .join(config)
                .join("agent")
                .join("sessions"),
        );
    }
    roots
}

/// path.resolve 的无 fs 部分：绝对化 + 规范化 `.`/`..`。
fn normalize_absolute(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// resolveEquivalentPath（pi-utils/dirs.ts:153-157）：realpath，失败回退
/// resolved 原样。
fn realpath_or(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// encodeRelativeSessionDirName（session-paths.ts:41-44）。
fn encode_relative(prefix: &str, rel: &Path) -> String {
    let encoded = rel.to_string_lossy().replace(['/', '\\', ':'], "-");
    if encoded.is_empty() {
        prefix.to_string()
    } else if prefix.ends_with('-') {
        format!("{prefix}{encoded}")
    } else {
        format!("{prefix}-{encoded}")
    }
}

/// encodeLegacyAbsoluteSessionDirName（session-paths.ts:36-39）。
fn encode_legacy(resolved: &Path) -> String {
    let text = resolved.to_string_lossy();
    let without_root = text.trim_start_matches(['/', '\\']);
    format!("--{}--", without_root.replace(['/', '\\', ':'], "-"))
}

/// getDefaultSessionDirName（session-paths.ts:62-95）：home 相对 → `-…`，
/// tmp 相对 → `-tmp-…`，否则 legacy 绝对路径编码。前缀比较用 canonical
/// （realpath），legacy 名用 resolved（非 realpath，与上游一致）。
pub(super) fn encode_session_dir_name(
    canonical: &Path,
    home: Option<&Path>,
    tmp: &Path,
    legacy_basis: &Path,
) -> String {
    if let Some(home) = home {
        if let Ok(rel) = canonical.strip_prefix(home) {
            return encode_relative("-", rel);
        }
    }
    if let Ok(rel) = canonical.strip_prefix(tmp) {
        return encode_relative("-tmp", rel);
    }
    encode_legacy(legacy_basis)
}

pub(crate) fn session_dir_name(workspace: &Path) -> String {
    let resolved = normalize_absolute(workspace);
    let canonical = realpath_or(&resolved);
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .map(|home| realpath_or(&normalize_absolute(&home)));
    let tmp = realpath_or(&std::env::temp_dir());
    encode_session_dir_name(&canonical, home.as_deref(), &tmp, &resolved)
}

/// 会话的 local:// 根目录候选：`<root>/<编码cwd>/<时间戳>_<sessionId>/local`。
/// artifacts 目录 = 会话文件去掉 .jsonl（session-manager.ts:109-112
/// artifactsDirectoryFor），local 根 = artifactsDir/local
/// （internal-urls/local-protocol.ts:243-251）。
pub(super) fn session_local_roots(
    roots: &[PathBuf],
    workspace: &Path,
    session_id: &str,
) -> Vec<PathBuf> {
    let mut locals = Vec::new();
    let dir_name = session_dir_name(workspace);
    let suffix = format!("_{session_id}");
    for root in roots {
        let parent = root.join(&dir_name);
        let Ok(entries) = std::fs::read_dir(&parent) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.ends_with(&suffix) || name.ends_with(".jsonl") {
                continue;
            }
            let local = entry.path().join("local");
            if local.is_dir() {
                locals.push(local);
            }
        }
    }
    locals
}
