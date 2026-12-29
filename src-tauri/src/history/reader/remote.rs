use super::*;
use base64::Engine as _;

/// 远程会话路径形状白名单。本地等价物 session_file_path 只认 db 登记的
/// 引擎 home 内文件;远程会话没有 db 行(remotePath 由插件会话源上报),
/// 用「绝对 .jsonl + 落在该引擎已知会话目录形态」收口,挡住借 IPC 读
/// 发行版内任意 .jsonl 文件。
pub(crate) fn is_plausible_remote_session_path(engine: &str, path: &str) -> bool {
    // 拒绝 `..` 段与 NUL:防止借拼路径逃出会话树。
    if !path.starts_with('/') || path.contains('\0') || path.split('/').any(|seg| seg == "..") {
        return false;
    }
    if engine == "codex" && (path.ends_with(".jsonl.zst") || path.contains("/archived_sessions/")) {
        let name = path.rsplit('/').next().unwrap_or_default();
        return (path.contains("/sessions/") || path.contains("/archived_sessions/"))
            && crate::engine::codex_usage::rollout_stem(name).is_some();
    }
    if !(path.ends_with(".jsonl") || (engine == "dsh" && path.ends_with(".jsonl.zstd"))) {
        return false;
    }
    let markers: &[&str] = match engine {
        // ~/.claude/projects/<encoded>/<sid>.jsonl;qoder 同构(.qoder*/projects)
        "claude" | "qoder" => &["/projects/"],
        // codex ~/.codex/sessions/…;kimi/grok/dsh 同样以 sessions 目录为根
        "codex" | "kimi" | "grok" | "dsh" | "agy" => &["/sessions/", "/session/"],
        // pi 家族:~/.{pi,omp}/agent/sessions/…
        "pi" | "omp" => &["/agent/sessions/"],
        _ => &["/sessions/", "/session/", "/projects/"],
    };
    markers.iter().any(|m| path.contains(m))
}

/// 远端压缩文件传输与本地解码后转录本共用的字节上限。
pub(super) const MAX_REMOTE_SESSION_BYTES: u64 = 64 * 1024 * 1024;

/// 只读传输原始文件字节;压缩转录本在本地解压,远端不依赖 zstd CLI。
/// `stat -L` 跟随符号链接核对真实文件大小;读取端再用 `head -c` 硬截到上限 + 1
/// 字节,即使文件在 stat 之后增长,远端也不会输出超过上限的载荷。
pub(super) fn remote_session_fetch_script(remote_path: &str) -> String {
    let quoted = crate::engine::wsl_transport::sh_quote(remote_path);
    let read_cap = MAX_REMOTE_SESSION_BYTES + 1;
    format!(
        "set -o pipefail; sz=$(stat -L -c %s -- {quoted} 2>/dev/null) || {{ echo '远程会话文件不可读' >&2; exit 3; }}; \
         [ \"$sz\" -le {MAX_REMOTE_SESSION_BYTES} ] || {{ echo \"远程会话文件过大(${{sz}}B,上限 {MAX_REMOTE_SESSION_BYTES}B)\" >&2; exit 4; }}; \
         head -c {read_cap} -- {quoted} | base64 -w0"
    )
}

/// 远端脚本最多输出 `limit + 1` 个原始字节的 base64(标准字母表、无换行),每 3 字节
/// 编成 4 个字符。接收端按这个长度封顶,并留少量余量给传输层补的换行符。
pub(super) fn remote_transfer_receive_cap(limit: u64) -> usize {
    let raw = limit.saturating_add(1);
    let encoded = raw.saturating_add(2) / 3 * 4;
    let with_slack = encoded.saturating_add(16);
    usize::try_from(with_slack).unwrap_or(usize::MAX)
}

/// 验证 Codex 身份。压缩记录必须读到最后一帧，截断或解压超限都不能发布。
/// 只保留与 discovery 相同范围的会话头，磁盘缓存仍是原始字节。
pub(super) fn validate_remote_codex(
    bytes: &[u8],
    compressed: bool,
    session_id: &str,
    limit: u64,
) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Read};
    let decode_error = |e| {
        if compressed {
            format!("远程转录本解压失败: {e}")
        } else {
            format!("远程转录本读取失败: {e}")
        }
    };
    let reader: Box<dyn Read + '_> = if compressed {
        Box::new(zstd::stream::read::Decoder::new(bytes).map_err(decode_error)?)
    } else {
        Box::new(bytes)
    };
    let mut decoded = BufReader::new(reader.take(limit + 1));
    let mut id = None;
    for line in decoded.by_ref().take(1024 * 1024).lines().take(8) {
        let line = line.map_err(decode_error)?;
        let text = line.trim_start_matches('\u{feff}').trim();
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        if value["type"] == "session_meta" {
            id = value["payload"]["id"].as_str().map(|s| s.trim().to_owned());
            break;
        }
    }
    if compressed {
        std::io::copy(&mut decoded, &mut std::io::sink()).map_err(decode_error)?;
        if decoded.get_ref().limit() == 0 {
            return Err(format!("远程转录本解压后过大(超过 {limit}B)"));
        }
    }
    match id.as_deref() {
        None | Some("") => Err("远程转录本缺少 Codex session_meta 会话标识".into()),
        Some(id) if id == session_id.trim() => Ok(()),
        Some(id) => Err(format!(
            "远程转录本会话身份不匹配: 请求 {session_id}, 实际 {id}"
        )),
    }
}

/// 同一路径在途的请求共享最后一次成功落盘的票号。取消或失败会释放引用，
/// 最后一个请求结束后，不需要再为这个路径保留票号。
pub(super) struct RemoteFetch {
    pub(super) path: PathBuf,
    pub(super) ticket: u64,
    newest: Arc<Mutex<u64>>,
}

impl RemoteFetch {
    pub(super) fn begin(path: PathBuf) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Weak;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        static ACTIVE: LazyLock<Mutex<HashMap<PathBuf, Weak<Mutex<u64>>>>> =
            LazyLock::new(|| Mutex::new(HashMap::new()));

        let mut active = ACTIVE.lock();
        active.retain(|_, state| state.strong_count() > 0);
        let newest = active
            .get(&path)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let state = Arc::new(Mutex::new(0));
                active.insert(path.clone(), Arc::downgrade(&state));
                state
            });
        Self {
            path,
            ticket: NEXT.fetch_add(1, Ordering::Relaxed),
            newest,
        }
    }

    pub(super) fn store(
        &self,
        engine: &str,
        session_id: &str,
        bytes: &[u8],
    ) -> Result<(), String> {
        if bytes.len() as u64 > MAX_REMOTE_SESSION_BYTES {
            return Err(format!("远程会话文件超过上限 {MAX_REMOTE_SESSION_BYTES}B"));
        }
        if engine == "codex" {
            let compressed = crate::engine::codex_usage::compressed_rollout(&self.path);
            validate_remote_codex(bytes, compressed, session_id, MAX_REMOTE_SESSION_BYTES)?;
        }

        // 只串行化同一缓存文件的比较和替换。内容相同也要推进票号。
        let mut newest = self.newest.lock();
        if self.ticket < *newest {
            return Ok(());
        }
        if !std::fs::read(&self.path).is_ok_and(|old| old == bytes) {
            let tmp = self
                .path
                .with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
            if let Err(error) =
                std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, &self.path))
            {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("写缓存失败: {error}"));
            }
            // 等长替换可能与旧文件落在同一毫秒，不能沿用旧解析。
            forget_parsed_session(&self.path);
        }
        *newest = self.ticket;
        Ok(())
    }
}

pub(super) struct FetchedRemoteTranscript {
    dir: PathBuf,
    fetch: RemoteFetch,
    raw: String,
}

impl std::fmt::Debug for FetchedRemoteTranscript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FetchedRemoteTranscript")
            .field("path", &self.fetch.path)
            .finish()
    }
}

impl FetchedRemoteTranscript {
    pub(super) fn store_blocking(self, engine: &str, session_id: &str) -> Result<PathBuf, String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(self.raw.trim())
            .map_err(|e| format!("远程转录本解码失败: {e}"))?;
        drop(self.raw);
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("创建缓存目录失败: {e}"))?;
        self.fetch.store(engine, session_id, &bytes)?;
        drop(bytes);
        Ok(self.fetch.path)
    }
}

/// Validate `remote_path` and pull the raw transcript over the workspace's
/// remote transport with ticket ordering and bounded transfer size. Blocking
/// decoding, cache writes, and parsing stay together in the caller's single
/// `spawn_blocking` task.
pub(super) async fn fetch_remote_session_bytes(
    db: &crate::db::Db,
    workspace_path: &str,
    engine: &str,
    session_id: &str,
    remote_path: &str,
) -> Result<FetchedRemoteTranscript, String> {
    use sha2::Digest as _;
    if !is_plausible_remote_session_path(engine, remote_path) {
        return Err(format!("远程会话路径不合法: {remote_path}"));
    }
    let transport = crate::engine::wsl_transport::transport_for_workspace(db, workspace_path)
        .ok_or_else(|| format!("工作区 {workspace_path} 未登记远程传输"))?;
    let dir = crate::paths::app_home().join("remote-sessions");
    let digest = sha2::Sha256::digest(format!(
        "{workspace_path}|{engine}|{session_id}|{remote_path}"
    ));
    let name: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    let compressed_codex = engine == "codex" && remote_path.ends_with(".jsonl.zst");
    let suffix = if compressed_codex {
        "jsonl.zst"
    } else {
        "jsonl"
    };
    // 远端 I/O 之前登记请求，避免先发后到的响应覆盖已经发布的新版。
    let fetch = RemoteFetch::begin(dir.join(format!("{name}.{suffix}")));
    let script = remote_session_fetch_script(remote_path);
    let receive_cap = remote_transfer_receive_cap(MAX_REMOTE_SESSION_BYTES);
    let raw =
        crate::engine::wsl_transport::run_script_output_bounded(&transport, &script, receive_cap)
            .await?;
    Ok(FetchedRemoteTranscript { dir, fetch, raw })
}

/// 远程工作区会话的历史回放:插件会话源把远端 jsonl 绝对路径随 `remotePath`
/// 上报;这里经引擎 spawn 同一套远程通道 `base64` 拉回转录本,落到本机缓存
/// 文件后复用既有解析/分页/子代理折叠。缓存文件仅在内容有变化时重写(stat
/// 签名不变 → 翻页命中解析缓存;显式强制刷新不依赖缓存文件的 stat)。
#[tauri::command]
pub async fn load_remote_session_page(
    state: tauri::State<'_, crate::AppState>,
    workspace_path: String,
    engine: String,
    session_id: String,
    remote_path: String,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: Option<bool>,
) -> Result<SessionPage, String> {
    let fetched = fetch_remote_session_bytes(
        &state.db,
        &workspace_path,
        &engine,
        &session_id,
        &remote_path,
    )
    .await?;
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let cache_path = fetched.store_blocking(&engine, &session_id)?;
        remote_session_page_blocking(
            &db,
            &engine,
            &session_id,
            &cache_path,
            limit,
            before_seq,
            force_reload.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(super) fn load_all_remote_session_messages_blocking(
    db: &crate::db::Db,
    engine: &str,
    session_id: &str,
    cache_path: &Path,
) -> Result<Vec<Message>, String> {
    let (accepted_frames, accepted_signature) = db.accepted_internal_frames(engine, session_id)?;
    if matches!(engine, "omp" | "pi" | "dsh") {
        return crate::history::extract::export_line_messages(engine, cache_path, &accepted_frames);
    }
    let cached = cached_session(
        engine,
        cache_path,
        &accepted_frames,
        &accepted_signature,
        true,
    )?;
    Ok(cached.parsed.messages.clone())
}

/// Read the complete parsed message list of a local or remote session for
/// full-transcript export, bypassing the timeline's per-page count and byte
/// budget while preserving `accepted_internal_frames` filtering. Remote
/// sessions pull the transcript once instead of once per page.
#[tauri::command]
pub async fn load_all_session_messages(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    session_id: String,
    workspace_path: Option<String>,
    remote_path: Option<String>,
    expected_file_path: Option<String>,
) -> Result<Vec<Message>, String> {
    if remote_path
        .as_ref()
        .is_some_and(|path| path.trim().is_empty())
    {
        return Err("export_source_mismatch".into());
    }
    let remote = remote_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(remote_path) = remote {
        let workspace_path = workspace_path
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "远程会话缺少工作区路径".to_string())?
            .to_string();
        let fetched = fetch_remote_session_bytes(
            &state.db,
            &workspace_path,
            &engine,
            &session_id,
            &remote_path,
        )
        .await?;
        let db = Arc::clone(&state.db);
        return tauri::async_runtime::spawn_blocking(move || {
            let cache_path = fetched.store_blocking(&engine, &session_id)?;
            load_all_remote_session_messages_blocking(&db, &engine, &session_id, &cache_path)
        })
        .await
        .map_err(|e| e.to_string())?;
    }

    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let workspace = workspace_path
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "Missing export workspace".to_string())?;
        load_all_session_messages_blocking(
            &db,
            &engine,
            &session_id,
            &workspace,
            expected_file_path
                .as_deref()
                .ok_or("export_source_mismatch")?,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}
