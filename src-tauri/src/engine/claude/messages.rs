use super::*;

impl ClaudeEngine {
    pub(super) fn on_system(&self, value: &Value, out: &mut Vec<EngineEvent>) {
        push_session_id(value, "session_id", out);
        let subtype = value.get("subtype").and_then(Value::as_str);
        if subtype == Some("api_retry") {
            // Live progress, not an error: the CLI backs off for
            // minutes (10 attempts, 30s+ delays) and then continues.
            // The run status line shows "重试中 x/y"; the detail
            // rides along for its tooltip.
            out.push(EngineEvent::Retry {
                attempt: value.get("attempt").and_then(Value::as_u64).unwrap_or(0),
                max: value
                    .get("max_retries")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                message: format_api_retry(value),
            });
        } else if subtype == Some("init") {
            report_init(value, out);
        } else if matches!(subtype, Some("task_started" | "task_progress" | "task_updated" | "task_notification")) {
            let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            if tasks.report(value.clone(), false, out) {
                *self.stopped_task_result_pending.lock().unwrap_or_else(|e| e.into_inner()) = true;
            }
        } else if subtype == Some("background_tasks_changed") {
            if let Some(tasks) = value.get("tasks").and_then(Value::as_array) {
                self.tasks.lock().unwrap_or_else(|e| e.into_inner()).roster(tasks, out);
            }
        } else if subtype == Some("compact_boundary") {
            if let Some(post_tokens) = value
                .get("compactMetadata")
                .and_then(|m| m.get("postTokens").or_else(|| m.get("post_tokens")))
                .and_then(Value::as_i64)
            {
                if let Ok(mut lock) = self.compact_post_tokens.lock() {
                    *lock = Some(post_tokens);
                }
                let usage_obj = serde_json::json!({
                    "input_tokens": post_tokens,
                    "total_tokens": post_tokens,
                });
                out.push(EngineEvent::Usage(usage_obj));
            }
        }
    }

    pub(super) fn on_assistant(&self, value: &Value, out: &mut Vec<EngineEvent>) {
        // Full message snapshot; used as session-id and actual model source.
        push_session_id(value, "session_id", out);
        let reported_model = value
            .get("message")
            .and_then(|m| m.get("model"))
            .or_else(|| value.get("model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let reported_effort = value
            .get("message")
            .and_then(|m| m.get("thinking_effort").or_else(|| m.get("effort")))
            .or_else(|| value.get("thinking_effort"))
            // Only use effort explicitly present in this streamed assistant
            // payload. Local transcript metadata is not response evidence.
            .or_else(|| value.get("effort"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // `<synthetic>` marks messages the CLI fabricated locally
        // (errors, interrupts, local commands): not a served model,
        // and it must not replace the displayed model either.
        let served_model = reported_model.filter(|model| !model.starts_with('<'));
        if let Some(model) = served_model.clone() {
            out.push(EngineEvent::Model(model));
        }
        if let Some(effort) = reported_effort.clone() {
            out.push(EngineEvent::Effort(effort));
        }
        // The response's own account of what ran.
        if served_model.is_some() || reported_effort.is_some() {
            out.push(EngineEvent::Served {
                model: served_model,
                effort: reported_effort,
            });
        }
    }

    pub(super) fn on_user(&self, value: &Value, out: &mut Vec<EngineEvent>) {
        // tool_result blocks carry permission denials as is_error
        // text (headless cannot prompt). Surface them so the UI can
        // offer a directory grant instead of letting the model
        // narrate a terminal prompt that does not exist.
        for (id, text) in tool_result_permission_denials(value) {
            // The denied call's structured input is authoritative:
            // resolve the real path argument by tool_use id and only
            // fall back to scraping the free-text error when the call
            // was never seen (e.g. resumed transcript) or carries no
            // path argument (e.g. Bash).
            let tool = id
                .as_ref()
                .and_then(|id| self.tool_names.lock().ok()?.get(id).cloned());
            if is_question_tool(tool.as_deref()) {
                continue;
            }
            let path = id
                .as_ref()
                .and_then(|id| self.tool_paths.lock().ok()?.get(id).cloned())
                .or_else(|| extract_absolute_path(&text));
            out.push(EngineEvent::PermissionDenied {
                tool,
                path,
                message: text,
                tool_use_id: id,
            });
        }
        self.report_tool_results(value, out);
    }

    fn report_tool_results(&self, value: &Value, out: &mut Vec<EngineEvent>) {
        // Tool result output emitted in response to tool_use. The
        // tool name is resolved from the tool_use_id recorded at
        // content_block_start, so the result patch lands on the
        // matching row even when tool calls run in parallel.
        if let Some(content) = value
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        {
            for block in content {
                if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                    continue;
                }
                let tool_call_id = block.get("tool_use_id").and_then(Value::as_str);
                let name = tool_call_id
                    .and_then(|id| {
                        self.tool_names
                            .lock()
                            .ok()
                            .and_then(|map| map.get(id).cloned())
                    })
                    .unwrap_or_default();
                // Error blocks are surfaced as permission denials
                // above (or narrated by the model); denial-shaped
                // text without is_error stays silent for the same
                // reason. Keep both out of the timeline panel to
                // avoid double-reporting — but the call is over
                // (a failed command is is_error), so tell the
                // run-activity panel to stop listing it as running.
                            let is_error = block
                    .get("is_error")
                    .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let is_permission_denial =
                                is_claude_permission_denial(&tool_result_block_text(block));
                            if is_error && !is_permission_denial {
                                let result = serde_json::json!({
                                    "isError": true,
                                    "aggregatedOutput": tool_result_block_text(block),
                                });
                                out.push(crate::engine::tool_result_patch_with_id(name, Some(&result), tool_call_id));
                                continue;
                            } else if is_error || is_permission_denial {
                    out.push(crate::engine::tool_settled(name, tool_call_id));
                    continue;
                }
                let res = value.get("toolUseResult").or_else(|| block.get("content"));
                out.push(crate::engine::tool_result_patch_with_id(
                    name,
                    res,
                    tool_call_id,
                ));
            }
        }
    }

    pub(super) fn on_result(&self, value: &Value, out: &mut Vec<EngineEvent>) {
        let receipt = {
            let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            let mut pending = self
                .stopped_task_result_pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *pending)
                && tasks.last_stop.take().is_some_and(|(id, session)| {
                    value["task_id"].as_str().is_none_or(|task| task == id)
                        && session
                            .as_deref()
                            .zip(value["session_id"].as_str())
                            .is_none_or(|(a, b)| a == b)
                        && tasks.current.get(&id).is_some_and(|task| {
                            task.stop_notified
                                && value["run_id"]
                                    .as_str()
                                    .is_none_or(|run| task.run.as_deref() == Some(run))
                                && value["tool_use_id"]
                                    .as_str()
                                    .is_none_or(|call| task.call.as_deref() == Some(call))
                        })
                })
        };
        // The next result consumes the eligibility, including a real result
        // or error. Only a blank successful zero-turn receipt is hidden.
        if receipt
            && value["num_turns"].as_u64() == Some(0)
            && value["is_error"].as_bool() != Some(true)
            && value["subtype"].as_str().is_none_or(|s| s == "success")
            && (value["result"].is_null()
                || value["result"]
                    .as_str()
                    .is_some_and(|s| s.trim().is_empty()))
        {
            return;
        }
        report_denials(value, out);
        let session_id = value
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let raw_usage = value.get("usage").cloned();
        let usage = if let Ok(mut lock) = self.compact_post_tokens.lock() {
            match lock.take() {
                Some(post_tokens) => Some(compact_usage(post_tokens, raw_usage.as_ref())),
                None => raw_usage,
            }
        } else {
            raw_usage
        }
        .map(|usage| attach_reported_context_window(usage, value));
        let is_error = value
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let subtype = value.get("subtype").and_then(Value::as_str).unwrap_or("");
        let localized_result = value
            .get("result")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty());
        if is_error || subtype.starts_with("error") {
            out.push(EngineEvent::Error(
                localized_result.unwrap_or("claude turn failed").to_string(),
            ));
        } else {
            // Local-only commands (`/usage`, `/context`, `/model`, ...)
            // finish with `num_turns: 0` and no stream events: the
            // CLI's answer exists only in `result`. Surface it as a
            // settled assistant message so selecting one is not a
            // blank turn. The stopped-task bookkeeping line returned
            // above (empty result), and model turns count at least one
            // turn.
            if value.get("num_turns").and_then(Value::as_u64) == Some(0) {
                if let Some(text) = localized_result {
                    out.push(EngineEvent::Message {
                        role: "assistant".to_string(),
                        text: text.to_string(),
                        path: None,
                        todos: None,
                        args: None,
                        result: None,
                        patch: false,
                        tool_call_id: None,
                    });
                }
            }
            out.push(EngineEvent::Done { session_id, usage });
        }
    }
}

fn report_init(value: &Value, out: &mut Vec<EngineEvent>) {
    // The CLI only expands built-in, plugin and MCP-prompt
    // commands in this session's parser; they have no file
    // under `commands/` or `skills/`, so the `/` picker would
    // never discover them on its own. Capture the advertised
    // names here and let the catalog merge them.
    if let Some(items) = value.get("slash_commands").and_then(Value::as_array) {
        let commands: Vec<_> = items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect();
        // [] explicitly disables commands. Missing or malformed
        // data is not an authoritative update to the catalog.
        if items.is_empty() || !commands.is_empty() {
            out.push(EngineEvent::SlashCommands(commands));
        }
    }
    // `system/init` is the only place the CLI reports which MCP
    // servers it actually loaded. Capture it as an engine event
    // (session-scoped snapshot for the MCP settings page); its
    // `tools` list lets us attribute `mcp__<server>__<tool>`
    // names back to each server.
    let servers = value
        .get("mcp_servers")
        .or_else(|| value.get("mcpServers"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())?;
                    let status = item
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|status| !status.is_empty())
                        .map(str::to_string);
                    Some((name.to_string(), status))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !servers.is_empty() {
        let tools = value
            .get("tools")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        out.push(EngineEvent::McpServers { servers, tools });
    }
}

fn report_denials(value: &Value, out: &mut Vec<EngineEvent>) {
    // Structured fallback: the final result lists every denial
    // of the turn. The frontend dedupes against the tool_result
    // signal above (same path), so double-reporting is harmless.
    if let Some(denials) = value.get("permission_denials").and_then(Value::as_array) {
        for denial in denials {
            let tool = denial
                .get("tool_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string);
            if is_question_tool(tool.as_deref()) {
                continue;
            }
            let path = denial
                .get("tool_input")
                .and_then(crate::engine::tool_path_arg);
            let tool_use_id = denial
                .get("tool_use_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string);
            if tool.is_some() || path.is_some() {
                out.push(EngineEvent::PermissionDenied {
                    tool,
                    path,
                    message: String::new(),
                    tool_use_id,
                });
            }
        }
    }
}

pub(super) fn on_control_request(value: &Value, out: &mut Vec<EngineEvent>) {
    // SDK control protocol asks. AskUserQuestion surfaces to the
    // UI; tool approvals are dispatched separately. MCP elicitation
    // and unknown subtypes receive an immediate response.
    let request = value.get("request");
    let subtype = request
        .and_then(|r| r.get("subtype"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let request_id = value
        .get("request_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    if request_id.is_empty() {
        return;
    }
    if subtype == "can_use_tool" {
        let tool_name = request
            .and_then(|r| r.get("tool_name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if tool_name == "AskUserQuestion" {
            out.push(EngineEvent::Question {
                request_id: request_id.to_string(),
                tool_use_id: request
                    .and_then(|r| r.get("tool_use_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                input: request
                    .and_then(|r| r.get("input"))
                    .cloned()
                    .unwrap_or(Value::Null),
            });
        } else {
            out.push(EngineEvent::ControlPermission {
                request_id: request_id.to_string(),
                tool_name,
                tool_use_id: request
                    .and_then(|r| r.get("tool_use_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                input: request
                    .and_then(|r| r.get("input"))
                    .cloned()
                    .unwrap_or(Value::Null),
            });
        }
    } else if subtype == "elicitation" {
        // MCP elicitation (form input / confirmation from an MCP
        // server). No form UI here: decline so the MCP tool call
        // settles instead of hanging the turn (issue #1432).
        out.push(EngineEvent::ElicitationDecline {
            request_id: request_id.to_string(),
        });
    } else {
        out.push(EngineEvent::ControlRequestError {
            request_id: request_id.to_string(),
            subtype: subtype.to_string(),
        });
    }
}
