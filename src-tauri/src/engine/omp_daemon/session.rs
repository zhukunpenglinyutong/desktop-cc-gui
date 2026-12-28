use super::*;

impl OmpDaemonClient {
    pub(super) async fn create_session(
        &self,
        workspace: &Path,
    ) -> Result<(String, LoadedSessionMeta), String> {
        let cwd = workspace.to_string_lossy().to_string();
        let mcp_servers = load_user_omp_mcp_servers();
        let result = self
            .rpc_call(
                "session/new",
                json!({ "cwd": cwd, "mcpServers": mcp_servers }),
                Some(SESSION_NEW_TIMEOUT),
            )
            .await?;
        let session_id = extract_session_id(&result)
            .ok_or_else(|| "OMP session/new 未返回 sessionId".to_string())?;
        let meta = build_loaded_meta(workspace, &session_id, &result);
        lock_unpoisoned(&self.loaded_sessions).insert(session_id.clone(), meta.clone());
        Ok((session_id, meta))
    }

    /// Load `session_id` into this daemon. OMP's ACP resume refuses a session
    /// whose last recorded model no longer exists ("Could not restore model",
    /// ACP runs without OMP's interactive fallback) and offers no way to pass
    /// a model with the resume. When the send names a usable `fallback_model`,
    /// a `model_change` entry is appended to the transcript (the same record
    /// OMP writes on a model switch) and the resume is retried; otherwise the
    /// user gets an actionable error instead of OMP's internal one.
    pub(super) async fn ensure_session_resumed(
        &self,
        session_id: &str,
        workspace: &Path,
        fallback_model: Option<&str>,
    ) -> Result<LoadedSessionMeta, String> {
        let lock = self.session_setup_lock(session_id);
        let _guard = lock.lock().await;
        self.resume_locked(session_id, workspace, fallback_model)
            .await
    }

    pub(super) async fn resume_locked(
        &self,
        session_id: &str,
        workspace: &Path,
        fallback_model: Option<&str>,
    ) -> Result<LoadedSessionMeta, String> {
        let cached = lock_unpoisoned(&self.loaded_sessions)
            .get(session_id)
            .cloned();
        if let Some(meta) = cached {
            let same_workspace = meta.workspace == workspace;
            let file_unchanged = match (&meta.session_file, &meta.session_file_stamp) {
                (Some(path), Some(expected)) => session_file_stamp(path).as_ref() == Some(expected),
                _ => true,
            };
            if same_workspace && file_unchanged {
                return Ok(meta);
            }
            if !file_unchanged {
                // Never call `session/close` on an externally modified file:
                // OMP appends a `custom/session_exit` record pointing at its
                // stale in-memory leaf, which orphans the leaf (or rewinds it
                // back to an old branch). Callers recycle an idle daemon with
                // SIGKILL instead.
                return Err(EXTERNAL_FILE_MODIFIED_ERR.to_string());
            }
            // Workspace changed while file is intact: safe to close and reload.
            self.rpc_call(
                "session/close",
                json!({ "sessionId": session_id }),
                Some(SESSION_CLOSE_TIMEOUT),
            )
            .await?;
            lock_unpoisoned(&self.loaded_sessions).remove(session_id);
        }
        let result = match self.resume_rpc(session_id, workspace).await {
            Ok(result) => result,
            Err(error) => {
                let Some(missing) = missing_restore_model(&error).map(str::to_string) else {
                    return Err(error);
                };
                let replacement = fallback_model
                    .filter(|model| *model != missing)
                    .ok_or_else(|| {
                        format!(
                            "该 OMP 会话上次使用的模型 {missing} 已不可用（可能已被删除），请在模型选择器中改选一个可用模型后重新发送"
                        )
                    })?;
                let path = locate_session_file(workspace, session_id).ok_or_else(|| {
                    format!(
                        "该 OMP 会话上次使用的模型 {missing} 已不可用，且找不到会话文件，无法切换到 {replacement}"
                    )
                })?;
                append_model_change(&path, replacement)?;
                self.resume_rpc(session_id, workspace)
                    .await
                    .map_err(|retry| match missing_restore_model(&retry) {
                        Some(still) => format!(
                            "该 OMP 会话的模型 {still} 已不可用，请在模型选择器中改选一个可用模型后重新发送"
                        ),
                        None => retry,
                    })?
            }
        };
        let meta = build_loaded_meta(workspace, session_id, &result);
        lock_unpoisoned(&self.loaded_sessions).insert(session_id.to_string(), meta.clone());
        Ok(meta)
    }

    async fn resume_rpc(&self, session_id: &str, workspace: &Path) -> Result<Value, String> {
        let cwd = workspace.to_string_lossy().to_string();
        let mcp_servers = load_user_omp_mcp_servers();
        self.rpc_call(
            "session/resume",
            json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": mcp_servers }),
            Some(SESSION_RESUME_TIMEOUT),
        )
        .await
    }

    pub(super) async fn apply_session_options(
        &self,
        session_id: &str,
        meta: &LoadedSessionMeta,
        requested_model: Option<&str>,
        requested_effort: Option<&str>,
        provider_hint: Option<&str>,
    ) -> Result<(Option<String>, Option<String>), String> {
        let mut current_model = meta.current_model.clone();
        let mut current_effort = meta.current_effort.clone();

        if let Some(model) = requested_model.map(str::trim).filter(|v| !v.is_empty()) {
            let resolved = resolve_model_value(model, &meta.available_models, provider_hint);
            if current_model.as_deref() != Some(resolved.as_str()) {
                let res = self
                    .rpc_call(
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": "model",
                            "value": resolved,
                        }),
                        Some(CONFIG_OPTION_TIMEOUT),
                    )
                    .await
                    .map_err(|error| format!("OMP 应用选定模型 `{model}` 失败: {error}"))?;
                current_model = parse_config_current(&res, "model").or(Some(resolved));
                if let Some(entry) = lock_unpoisoned(&self.loaded_sessions).get_mut(session_id) {
                    entry.current_model = current_model.clone();
                    let refreshed = parse_available_models(&res);
                    if !refreshed.is_empty() {
                        entry.available_models = refreshed;
                    }
                }
            }
        }

        if let Some(effort) = requested_effort.map(str::trim).filter(|v| !v.is_empty()) {
            if current_effort.as_deref() != Some(effort) {
                let res = self
                    .rpc_call(
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": "thinking",
                            "value": effort,
                        }),
                        Some(CONFIG_OPTION_TIMEOUT),
                    )
                    .await
                    .map_err(|error| format!("OMP 应用推理强度 `{effort}` 失败: {error}"))?;
                current_effort =
                    parse_config_current(&res, "thinking").or_else(|| Some(effort.to_string()));
                if let Some(entry) = lock_unpoisoned(&self.loaded_sessions).get_mut(session_id) {
                    entry.current_effort = current_effort.clone();
                }
            }
        }

        Ok((current_model, current_effort))
    }

    pub(super) fn refresh_session_file_stamp(&self, session_id: &str, workspace: &Path) {
        let mut sessions = lock_unpoisoned(&self.loaded_sessions);
        let Some(entry) = sessions.get_mut(session_id) else {
            return;
        };
        if entry.session_file.is_none() {
            entry.session_file = locate_session_file(workspace, session_id);
        }
        entry.session_file_stamp = entry.session_file.as_deref().and_then(session_file_stamp);
    }

    pub(super) async fn close_idle_session(&self, session_id: &str) -> Result<(), String> {
        let lock = self.session_setup_lock(session_id);
        let _guard = lock.lock().await;
        if self.has_active_turn(session_id) {
            return Err("该 OMP 会话的上一轮仍在运行，请稍后再发送".into());
        }
        if self.is_session_externally_modified(session_id) {
            return Err(EXTERNAL_FILE_MODIFIED_ERR.to_string());
        }
        if self.has_loaded_session(session_id) && self.is_alive() {
            // Retain the handle on failure so a retry still has to release it.
            self.rpc_call(
                "session/close",
                json!({ "sessionId": session_id }),
                Some(SESSION_CLOSE_TIMEOUT),
            )
            .await?;
        }
        lock_unpoisoned(&self.loaded_sessions).remove(session_id);
        let mut locks = lock_unpoisoned(&self.setup_locks);
        // Keep one shared lock if another setup is already queued. With
        // no waiters, only the map and this call own a reference.
        if Arc::strong_count(&lock) == 2 {
            locks.remove(session_id);
        }
        Ok(())
    }
}

// ==================== Model & configOption helpers ====================

fn parse_config_current(result: &Value, config_id: &str) -> Option<String> {
    result
        .get("configOptions")
        .and_then(Value::as_array)?
        .iter()
        .find(|opt| opt.get("id").and_then(Value::as_str) == Some(config_id))
        .and_then(|opt| opt.get("currentValue"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn parse_available_models(result: &Value) -> Vec<String> {
    result
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|opts| {
            opts.iter()
                .find(|opt| opt.get("id").and_then(Value::as_str) == Some("model"))
        })
        .and_then(|opt| opt.get("options"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("value")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Resolve a requested model selector against the ACP session's advertised
/// `provider/modelId` list: exact match first; a bare `modelId` prefers the
/// session's own channel (`provider_hint`) because several channels can
/// expose the same id, and only then falls back to the first suffix match;
/// anything else passes through unchanged.
pub(crate) fn resolve_model_value(
    requested: &str,
    available: &[String],
    provider_hint: Option<&str>,
) -> String {
    if available.iter().any(|candidate| candidate == requested) {
        return requested.to_string();
    }
    if !requested.contains('/') {
        if let Some(provider) = provider_hint.map(str::trim).filter(|p| !p.is_empty()) {
            let preferred = format!("{provider}/{requested}");
            if available.iter().any(|candidate| *candidate == preferred) {
                return preferred;
            }
        }
        let suffix = format!("/{requested}");
        if let Some(matched) = available
            .iter()
            .find(|candidate| candidate.ends_with(&suffix))
        {
            return matched.clone();
        }
    }
    requested.to_string()
}

fn build_loaded_meta(workspace: &Path, session_id: &str, result: &Value) -> LoadedSessionMeta {
    let session_file = locate_session_file(workspace, session_id);
    let session_file_stamp = session_file.as_deref().and_then(session_file_stamp);
    LoadedSessionMeta {
        workspace: workspace.to_path_buf(),
        current_model: parse_config_current(result, "model"),
        current_effort: parse_config_current(result, "thinking"),
        available_models: parse_available_models(result),
        session_file,
        session_file_stamp,
    }
}

/// Best-effort lookup of `<agent_dir>/sessions/<encoded_cwd>/*_<session_id>.jsonl`
/// so external edits to a session file can invalidate the daemon's cached handle.
pub(super) fn locate_session_file(workspace: &Path, session_id: &str) -> Option<PathBuf> {
    let agent_dir = crate::engine::pi_family_auth::agent_dir("omp").ok()?;
    let sessions_dir = agent_dir.join("sessions");
    let suffix = format!("_{session_id}.jsonl");
    let primary = session_dir_name(workspace);
    let canonical = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let text = canonical.to_string_lossy();
    let stripped = text
        .strip_prefix(r"\\?\")
        .unwrap_or(&text)
        .trim_start_matches(['/', '\\']);
    let legacy = format!("--{}--", stripped.replace(['/', '\\', ':'], "-"));
    for dir_name in [primary, legacy] {
        let Ok(entries) = std::fs::read_dir(sessions_dir.join(&dir_name)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_str().is_some_and(|n| n.ends_with(&suffix)) {
                return Some(entry.path());
            }
        }
    }
    None
}

/// `provider/id` selector for a send's model: already-qualified ids pass
/// through, a bare id is qualified with the session's channel, anything else
/// is unusable as a transcript model record.
pub(super) fn qualified_model(model: Option<&str>, provider_hint: Option<&str>) -> Option<String> {
    let model = model.map(str::trim).filter(|m| !m.is_empty())?;
    if model.contains('/') {
        return Some(model.to_string());
    }
    let provider = provider_hint.map(str::trim).filter(|p| !p.is_empty())?;
    Some(format!("{provider}/{model}"))
}

/// The model OMP failed to restore, from its `Could not restore model <id>`
/// resume error (possibly wrapped as `rpc:<code>:Internal error: ...`).
pub(super) fn missing_restore_model(error: &str) -> Option<&str> {
    const MARKER: &str = "Could not restore model ";
    let start = error.find(MARKER)? + MARKER.len();
    let token = error[start..].split_whitespace().next()?;
    let token = token.trim_end_matches(['.', ',', ')', '"', '\'']);
    (!token.is_empty()).then_some(token)
}

/// Append a `model_change` entry (role `default`) chained onto the
/// transcript's current leaf, the record OMP itself writes on a model switch,
/// so the next resume restores `model` instead of a deleted one.
pub(super) fn append_model_change(path: &Path, model: &str) -> Result<(), String> {
    use std::io::Write as _;
    let bytes = std::fs::read(path).map_err(|e| format!("读取 OMP 会话文件失败: {e}"))?;
    let last_line = bytes
        .split(|byte| *byte == b'\n')
        .rev()
        .map(|line| String::from_utf8_lossy(line))
        .find(|line| !line.trim().is_empty());
    let parent_id = match last_line {
        Some(line) => {
            let entry: Value = serde_json::from_str(line.trim())
                .map_err(|e| format!("OMP 会话文件末行无法解析，未切换模型: {e}"))?;
            if entry.get("type").and_then(Value::as_str) == Some("session") {
                Value::Null
            } else {
                entry
                    .get("id")
                    .and_then(Value::as_str)
                    .map(|id| Value::String(id.to_string()))
                    .ok_or_else(|| "OMP 会话文件末行缺少 id，未切换模型".to_string())?
            }
        }
        None => return Err("OMP 会话文件为空，未切换模型".to_string()),
    };
    let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    let entry = json!({
        "type": "model_change",
        "id": id,
        "parentId": parent_id,
        "timestamp": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        "model": model,
        "role": "default",
    });
    let mut line = String::new();
    if bytes.last().is_some_and(|byte| *byte != b'\n') {
        line.push('\n');
    }
    line.push_str(&entry.to_string());
    line.push('\n');
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()))
        .map_err(|e| format!("写入 OMP 会话文件失败: {e}"))
}
