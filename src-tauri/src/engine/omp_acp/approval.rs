use super::*;

use super::session_paths::{omp_sessions_roots, session_local_roots};

// ==================== elicitation 识别与审批帧 ====================

/// 严格识别计划审批 elicitation：mode=form 且 value 属性的 enum 恰好是
/// 两个计划选项（acp-agent.ts:354-365 的表单封装 + :2015 的
/// enum:[APPROVE_OPTION, REFINE_OPTION]）。ask 工具的 elicitation（别的
/// schema）不落入此分支。
pub(super) fn is_plan_approval_elicitation(params: &Value) -> bool {
    if params.get("mode").and_then(Value::as_str) != Some("form") {
        return false;
    }
    let Some(enum_values) = params
        .get("requestedSchema")
        .and_then(|schema| schema.get("properties"))
        .and_then(|props| props.get("value"))
        .and_then(|value| value.get("enum"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    enum_values.len() == 2
        && enum_values
            .iter()
            .any(|value| value.as_str() == Some(APPROVE_OPTION))
        && enum_values
            .iter()
            .any(|value| value.as_str() == Some(REFINE_OPTION))
}

/// 审批/修改两个回复帧，从 acp-agent.ts 的 elicitation 处理代码精确还原：
/// elicitFormFromAcpClient 把表单结果读作 `content.value`（:375-379），
/// 批准判定是 `value === "Approve and execute"` 严格相等（:2021）。帧的
/// result 形状是 CreateElicitationResponse
/// （pi-utils/src/acp/protocol.ts:440-443：
/// `{action:"accept", content:{...}}`）。
pub(super) fn approval_frames(rpc_id: &Value) -> Value {
    json!({
        "approve": jsonrpc_result_response(rpc_id, json!({
            "action": "accept",
            "content": { "value": APPROVE_OPTION },
        })),
        "changes": jsonrpc_result_response(rpc_id, json!({
            "action": "accept",
            "content": { "value": REFINE_OPTION },
        })),
    })
}

/// 解析 elicitation message：
/// `Approve plan "<title>" and start implementation?\n\n<前12行预览><\n…?>`
/// （acp-agent.ts:2009-2013）。返回 (标题, 预览文本)。
pub(super) fn parse_approval_message(message: &str) -> Option<(String, String)> {
    let rest = message.strip_prefix("Approve plan \"")?;
    let (title, after) = rest.split_once("\" and start implementation?")?;
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let preview = after.strip_prefix("\n\n").unwrap_or(after);
    Some((title.to_string(), preview.to_string()))
}

/// 把文件正文与 elicitation 预览逐字绑定：预览 = 前 12 行 join("\n")，
/// 超过 12 行时末尾追加 "\n…"（acp-agent.ts:2010-2012）。两个方向的
/// 省略号语义都校验，对不上就不是本次提案的正文。
pub(super) fn preview_matches(content: &str, preview: &str) -> bool {
    let (preview_body, had_ellipsis) = match preview.strip_suffix("\n…") {
        Some(body) => (body, true),
        None => (preview, false),
    };
    let lines: Vec<&str> = content.split('\n').collect();
    let head = lines
        .iter()
        .take(12)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    head == preview_body && (lines.len() > 12) == had_ellipsis
}

/// approved-plan.ts normalizePlanTitle 的净化规则（:21-46）。elicitation
/// 标题本身已是净化产物，这里防御性复算，保证拼出的文件名白名单合法。
fn sanitize_title(title: &str) -> String {
    let trimmed = title.trim();
    let without_ext = if trimmed.len() >= 3 && trimmed.to_ascii_lowercase().ends_with(".md") {
        &trimmed[..trimmed.len() - 3]
    } else {
        trimmed
    };
    let mut out = String::new();
    let mut last_dash = false;
    for ch in without_ext.chars() {
        if ch.is_whitespace() {
            if !last_dash && !out.is_empty() {
                out.push('-');
                last_dash = true;
            }
        } else if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
            last_dash = ch == '-';
        }
    }
    out.trim_matches('-').to_string()
}

/// planSlugFromSupplied（approved-plan.ts:117-126）：标题净化后去掉尾部
/// `-plan`（大小写不敏感），空结果回退净化标题本身。
pub(super) fn slug_from_title(title: &str) -> Option<String> {
    let sanitized = sanitize_title(title);
    if sanitized.is_empty() {
        return None;
    }
    let lower = sanitized.to_ascii_lowercase();
    let slug = lower
        .strip_suffix("-plan")
        .map(|stem| sanitized[..stem.len()].to_string())
        .filter(|stem| !stem.is_empty());
    Some(slug.unwrap_or(sanitized))
}

/// 计划文件候选名，顺序对齐 resolveApprovedPlan
/// （approved-plan.ts:156-187）：slug 推导 → 扫描外的状态路径 PLAN.md →
/// 扫描到的 *plan.md 新到旧（#listAcpLocalPlanFiles 的 /plan\.md$/i，
/// acp-agent.ts:1969-1988）→ PLAN.md 兜底。去重保序。
fn plan_candidate_names(local_root: &Path, slug: Option<&str>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if let Some(slug) = slug {
        names.push(format!("{slug}-plan.md"));
    }
    let mut scanned: Vec<(String, SystemTime)> = std::fs::read_dir(local_root)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let is_plan = name.to_ascii_lowercase().ends_with("plan.md");
                    let is_file = entry
                        .file_type()
                        .map(|kind| kind.is_file())
                        .unwrap_or(false);
                    if is_plan && is_file {
                        let mtime = entry
                            .metadata()
                            .and_then(|meta| meta.modified())
                            .unwrap_or(SystemTime::UNIX_EPOCH);
                        Some((name, mtime))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    scanned.sort_by(|left, right| right.1.cmp(&left.1));
    let scanned_names: Vec<String> = scanned.into_iter().map(|(name, _)| name).collect();
    if !scanned_names.iter().any(|name| name == "PLAN.md") {
        names.push("PLAN.md".to_string());
    }
    names.extend(scanned_names);
    names.push("PLAN.md".to_string());
    let mut seen = std::collections::HashSet::new();
    names.retain(|name| seen.insert(name.clone()));
    names
}

/// 白名单读取单个计划文件候选：文件名必须是单层 *plan.md；符号链接逃逸
/// 出 local 根即拒绝；大小上限 1 MiB；文件不存在返回 Ok(None) 让下一个
/// 候选上场。读到的正文由调用方算 content_hash。
pub(super) fn read_plan_candidate(local_root: &Path, name: &str) -> Result<Option<String>, String> {
    if name.is_empty()
        || name.contains(['/', '\\'])
        || name.contains("..")
        || !name.to_ascii_lowercase().ends_with("plan.md")
    {
        return Err(format!("计划文件名 `{name}` 不在白名单内"));
    }
    let candidate = local_root.join(name);
    let root_canonical = std::fs::canonicalize(local_root)
        .map_err(|error| format!("计划目录 {} 不可读: {error}", local_root.display()))?;
    let file_canonical = match std::fs::canonicalize(&candidate) {
        Ok(path) => path,
        // 不存在（含悬空符号链接）= 该候选落空，尝试下一个。
        Err(_) => return Ok(None),
    };
    if !file_canonical.starts_with(&root_canonical) {
        return Err(format!(
            "计划文件 `{name}` 经符号链接逃逸出 OMP 会话 artifacts 目录，拒绝读取"
        ));
    }
    let meta = std::fs::metadata(&file_canonical).map_err(|error| error.to_string())?;
    if !meta.is_file() {
        return Ok(None);
    }
    if meta.len() > MAX_PLAN_BYTES as u64 {
        return Err(format!("计划文件 `{name}` 超过 1 MiB 上限，拒绝读取"));
    }
    let bytes = std::fs::read(&file_canonical).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_PLAN_BYTES {
        return Err(format!("计划文件 `{name}` 超过 1 MiB 上限，拒绝读取"));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("计划文件 `{name}` 不是合法 UTF-8，拒绝当作计划正文"))
}

/// 定位并核验本次提案的计划文件：elicitation 只带前 12 行预览，全文必须
/// 从计划文件读；「前 12 行 == 预览」把提案与正文版本绑在一起，对不上
/// 绝不批准（PRD §5-OMP.3）。返回 (全文, elicitation 标题)。
pub(super) fn load_verified_plan(
    local_roots: &[PathBuf],
    params: &Value,
) -> Result<(String, String), String> {
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .ok_or_else(|| "OMP 计划 elicitation 缺少 message，无法核验正文".to_string())?;
    let (title, preview) = parse_approval_message(message).ok_or_else(|| {
        "OMP 计划 elicitation 的 message 不是计划审批格式，拒绝凭摘要批准".to_string()
    })?;
    if local_roots.is_empty() {
        return Err(
            "在本机 OMP 会话目录中找不到该会话的 artifacts 目录（自定义 session-dir/profile 布局未覆盖），按失败关闭拒绝批准"
                .to_string(),
        );
    }
    let slug = slug_from_title(&title);
    let mut saw_plan_file = false;
    for root in local_roots {
        for name in plan_candidate_names(root, slug.as_deref()) {
            let Some(content) = read_plan_candidate(root, &name)? else {
                continue;
            };
            saw_plan_file = true;
            if preview_matches(&content, &preview) {
                return Ok((content, title));
            }
        }
    }
    Err(if saw_plan_file {
        "计划文件与 elicitation 预览不一致（提案后正文被改动？），按失败关闭拒绝批准；请让引擎重新提案"
            .to_string()
    } else {
        "OMP 会话 artifacts 目录中没有计划文件（local://*plan.md），按失败关闭拒绝批准".to_string()
    })
}

/// 正文第一个 markdown 一级标题（approved-plan.ts firstLevelOneHeading:
/// `/^[ \t]*#[ \t]+(.+?)[ \t]*$/m`）。
pub(super) fn first_heading(content: &str) -> Option<String> {
    for line in content.lines() {
        let line = line.trim_start_matches([' ', '\t']);
        let Some(rest) = line.strip_prefix('#') else {
            continue;
        };
        if rest.starts_with('#') || !rest.starts_with([' ', '\t']) {
            continue;
        }
        let title = rest.trim_matches([' ', '\t']);
        if !title.is_empty() {
            return Some(title.to_string());
        }
    }
    None
}

// ==================== 停车与事件投影 ====================

/// 停住一次计划提案：完整正文核验通过后 dispatch PlanReviewReady（上下文
/// 形状 = 契约的 stdin 停车约定：{route, contentHash, frames} 顶层平铺，
/// revision 由后端注入）。核验失败 = fail-closed：dispatch Error 落定，
/// 绝不让等待点在正文不可核验时被批准；Error 落定会杀掉进程树，CLI 侧的
/// elicitation 随连接断开落入 refine 语义（acp-agent.ts:2018-2021）。
/// 两种结局都不写回复帧——返回 None，读循环据此等待/退出。
pub(super) fn park_plan_review(
    core: &TurnCore,
    state: &mut TurnState,
    workspace: &Path,
    session_id: &str,
    rpc_id: &Value,
    params: &Value,
) -> Option<Value> {
    match build_review(core, workspace, session_id, rpc_id, params) {
        Ok((record, context)) => {
            core.dispatch_event(
                state,
                EngineEvent::PlanReviewReady {
                    record: Box::new(record),
                    context,
                },
            );
        }
        Err(error) => {
            core.dispatch_event(state, EngineEvent::Error(error));
        }
    }
    None
}

fn build_review(
    core: &TurnCore,
    workspace: &Path,
    session_id: &str,
    rpc_id: &Value,
    params: &Value,
) -> Result<(PlanReview, Value), String> {
    let roots = omp_sessions_roots();
    let locals = session_local_roots(&roots, workspace, session_id);
    let (content, proposed_title) = load_verified_plan(&locals, params)?;
    let title = first_heading(&content).unwrap_or(proposed_title);
    let hash = plan_review::content_hash(&content);
    let now = plan_review::now_ms();
    let record = PlanReview {
        // 同一会话的每次再提案递增同一 plan_id 的 revision（record_review
        // 自动 supersede 旧版本）；elicitation 的 rpc id 存 native_plan_id。
        plan_id: format!("omp-acp-plan/{session_id}"),
        engine: core.engine_id.clone(),
        session_id: session_id.to_string(),
        workspace_path: workspace.to_string_lossy().into_owned(),
        run_id: Some(core.run_id.clone()),
        revision: 0,
        title,
        content,
        content_hash: hash.clone(),
        complete: true,
        review_kind: PlanReviewKind::NativeRequest,
        native_plan_id: Some(jsonrpc_id_key(rpc_id).unwrap_or_else(|| rpc_id.to_string())),
        // 批准后同一 turn 继续执行，沿用本次启动的非 bypass 工具策略
        // （命令行没有 --auto-approve；PRD §1 不变量 4：批准不改变权限）。
        exec_permission: "auto".to_string(),
        status: PlanStatus::AwaitingReview,
        execution: PlanExecution::NotStarted,
        decision: None,
        decision_intent_at: None,
        applied_at: None,
        created_at: now,
        updated_at: now,
        superseded_by: None,
    };
    let context = json!({
        "route": "stdin",
        "contentHash": hash,
        "frames": approval_frames(rpc_id),
    });
    Ok((record, context))
}
