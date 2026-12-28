use super::*;

impl TurnCore {
    pub(super) fn denied(
        &self,
        state: &mut TurnState,
        tool: Option<String>,
        path: Option<String>,
        message: String,
        tool_use_id: Option<String>,
    ) {
        if tool_use_id
            .as_ref()
            .is_some_and(|id| state.resolved_denials.contains(id))
        {
            return;
        }
        // Not terminal either: the CLI works around the denial and
        // the turn continues — the UI offers the grant alongside.
        state.gen_end();
        state.push(
            &self.sink,
            &self.run_id,
            &self.engine_id,
            "permission_denied",
            serde_json::json!({
                "tool": tool,
                "path": path,
                "message": message,
                "toolUseId": tool_use_id,
            }),
        );
    }

    pub(super) fn question(
        &self,
        state: &mut TurnState,
        request_id: String,
        tool_use_id: Option<String>,
        input: Value,
    ) {
        // Park the ask: the answer command rebuilds updatedInput from
        // this exact input (the control protocol wants the full tool
        // input back, with the answers merged in).
        state.gen_end();
        if let Some(entry) = self.registry.get(&self.run_id) {
            if let Ok(mut questions) = entry.questions.lock() {
                let parked_input = if self.engine_id == "codebuddy" {
                    serde_json::json!({
                        "codebuddyQuestion": { "input": input, "toolUseId": tool_use_id },
                    })
                } else if self.engine_id == "claude" {
                    serde_json::json!({ "claudeQuestion": input })
                } else {
                    input.clone()
                };
                questions.insert(request_id.clone(), parked_input);
            }
        }
        state.push(
            &self.sink,
            &self.run_id,
            &self.engine_id,
            "question",
            serde_json::json!({
                "requestId": request_id,
                "toolUseId": tool_use_id,
                "input": input,
            }),
        );
    }

    pub(super) fn plan_draft(
        &self,
        state: &mut TurnState,
        plan_id: String,
        text: String,
        replace: bool,
    ) {
        // 草稿只是预览:不落盘为可审批版本,UI 不得据此激活批准。
        state.push(
            &self.sink,
            &self.run_id,
            &self.engine_id,
            "plan_draft",
            serde_json::json!({
                "planId": plan_id,
                "text": text,
                "replace": replace,
            }),
        );
    }

    pub(super) fn plan_ready(
        &self,
        state: &mut TurnState,
        record: Box<plan_review::PlanReview>,
        context: Value,
    ) {
        state.gen_end();
        // 完整正文 + 等待点确认后才落盘/下发 awaiting_review;原生
        // 回复上下文只停在后端注册表,事件载荷永不含它。
        let mut record = *record;
        if let Some(db) = &self.db {
            match plan_review::record_review(db, &record) {
                Ok(revision) => record.revision = revision,
                Err(error) => {
                    // 审批事实源写不进去就不能假装可审批:按错误
                    // 落定,原生上下文不停车,等待点随运行结束消亡。
                    self.dispatch_event(
                        state,
                        EngineEvent::Error(format!("plan review could not be persisted: {error}")),
                    );
                    return;
                }
            }
        }
        // next_turn(Codex)没有活的原生请求:计划轮次已正常结束,
        // 批准=另起一次执行 turn;审批元数据在记录本体(session_id=
        // 线程、native_plan_id=item、content_hash),不停车——否则
        // 运行一结束就被 expire,用户永远批不了。native_request 才
        // 停车,形状与 respond_plan_review 的读取约定一致:
        // {revision, route, frames, ...} 顶层平铺——context 是适配器
        // 产出的对象,revision 由后端注入,适配器不得占用该键。
        if record.review_kind == plan_review::PlanReviewKind::NativeRequest {
            if let Some(entry) = self.registry.get(&self.run_id) {
                if let Ok(mut plans) = entry.plans.lock() {
                    let mut parked = context;
                    if let Some(map) = parked.as_object_mut() {
                        map.insert(
                            "revision".to_string(),
                            serde_json::Value::from(record.revision),
                        );
                    } else {
                        parked = serde_json::json!({
                            "revision": record.revision,
                            "opaque": parked,
                        });
                    }
                    plans.insert(record.plan_id.clone(), parked);
                }
            }
        }
        let payload = serde_json::to_value(&record)
            .unwrap_or_else(|_| serde_json::json!({ "planId": record.plan_id }));
        state.push(
            &self.sink,
            &self.run_id,
            &self.engine_id,
            "plan_review",
            payload,
        );
    }

    pub(super) fn plan_settled(
        &self,
        state: &mut TurnState,
        plan_id: String,
        revision: i64,
        status: String,
    ) {
        if let Some(entry) = self.registry.get(&self.run_id) {
            if let Ok(mut plans) = entry.plans.lock() {
                plans.remove(&plan_id);
            }
        }
        self.push_plan_settled(state, plan_id, revision, status);
    }

    pub(super) fn push_plan_settled(
        &self,
        state: &mut TurnState,
        plan_id: String,
        revision: i64,
        status: String,
    ) {
        state.push(
            &self.sink,
            &self.run_id,
            &self.engine_id,
            "plan_review_settled",
            serde_json::json!({
                "planId": plan_id,
                "revision": revision,
                "status": status,
            }),
        );
    }

    pub(super) fn agent_settled(&self, state: &mut TurnState) {
        // 等价一次性模式的 EOF 收尾(见下方 finalize):未恢复的尝试
        // 错误按 Error 落定,否则正常 Done。Done 分支会关掉 stdin,
        // rpc 进程随之 drain 退出,EOF 收尾看到 saw_done 自然空转。
        let event = match state.attempt_error.take() {
            Some(error) => EngineEvent::Error(error),
            None => EngineEvent::Done {
                session_id: None,
                usage: None,
            },
        };
        self.dispatch_event(state, event);
    }

    pub(super) fn question_settled(&self, state: &mut TurnState, request_id: String) {
        if let Some(entry) = self.registry.get(&self.run_id) {
            if let Ok(mut questions) = entry.questions.lock() {
                questions.remove(&request_id);
            }
        }
        self.push_question_settled(state, &request_id);
    }

    pub(super) fn push_question_settled(&self, state: &mut TurnState, request_id: &str) {
        state.permission_deadlines.remove(request_id);
        state.push(
            &self.sink,
            &self.run_id,
            &self.engine_id,
            "question_settled",
            serde_json::json!({ "requestId": request_id }),
        );
    }

    pub(super) fn permission(
        &self,
        state: &mut TurnState,
        request_id: String,
        tool_name: String,
        tool_use_id: Option<String>,
        input: Value,
        keep_stdin: bool,
    ) {
        if self.engine_id == "claude"
            && self.sink.is_chat()
            && !state.awaiting_followup
            && !keep_stdin
            && tool_name != "ExitPlanMode"
            && !tool_name.trim().is_empty()
            && input.is_object()
        {
            if let Some(entry) = self.registry.get(&self.run_id) {
                if let Ok(mut questions) = entry.questions.lock() {
                    if questions.contains_key(&request_id) {
                        return;
                    }
                    questions.insert(
                        request_id.clone(),
                        serde_json::json!({
                            "claudePermission": input,
                            "toolName": tool_name,
                            "toolUseId": tool_use_id,
                        }),
                    );
                    drop(questions);
                    self.announce_tool_permission(
                        state,
                        &request_id,
                        &tool_name,
                        tool_use_id.as_deref(),
                        &input,
                    );
                    return;
                }
            }
        }
        let line = crate::engine::claude::tool_permission_response(
            &request_id,
            &tool_name,
            Err(ToolDenial::Unshown),
        )
        .to_string();
        tokio::spawn(self.registry.write_line(&self.run_id, line));
    }

    pub(super) fn decline_elicitation(&self, request_id: String) {
        // No elicitation form in this client: decline in place so the
        // MCP tool call settles with a declined result instead of
        // parking the turn forever (issue #1432). The reply is an MCP
        // elicitation result (`action`), not a permission decision
        // (`behavior`). Best effort, same as the deny above.
        let line = serde_json::json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": { "action": "decline" },
            },
        })
        .to_string();
        tokio::spawn(self.registry.write_line(&self.run_id, line));
    }

    pub(super) fn request_error(&self, request_id: String, subtype: String) {
        // Unknown control_request subtype: reply with an error so the
        // CLI is not left parked on a response that never comes (the
        // official SDK's fallback for unsupported subtypes). Best
        // effort, same as the deny above.
        let line = serde_json::json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": request_id,
                "error": format!("unsupported control request subtype: {subtype}"),
            },
        })
        .to_string();
        tokio::spawn(self.registry.write_line(&self.run_id, line));
    }
}
