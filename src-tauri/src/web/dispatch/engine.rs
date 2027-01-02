use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendMessageArgs {
    run_id: Option<String>,
    engine: String,
    workspace_path: String,
    session_id: Option<String>,
    prompt: String,
    #[serde(default)]
    prompt_contributions: Vec<crate::engine::PromptContribution>,
    /// ccgui 内置 `/compact`：OMP 走原生 compact RPC 命令。默认值让旧客户端保持可用。
    #[serde(default)]
    native_compact: Option<bool>,
    image_paths: Option<Vec<String>>,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    #[serde(default)]
    follow_desktop_permission: bool,
    provider_id: Option<String>,
    /// Desktop-only feature; default keeps older web clients compatible.
    #[serde(default)]
    computer_use: Option<bool>,
    /// 记忆工具挂载（memory/mcp.rs）：默认值让旧客户端保持可用。
    #[serde(default)]
    memory_bot: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionIdArgs {
    session_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrewarmOmpArgs {
    workspace_path: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    permission: Option<String>,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    memory_bot: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunIdsArgs {
    run_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnswerQuestionArgs {
    session_id: String,
    request_id: String,
    /// Question text → chosen label(s); `None` is the user's skip/dismiss.
    #[serde(default)]
    answers: Option<Value>,
}

impl SendMessageArgs {
    // Validate at dispatch, including queued messages. Neither escalation nor
    // revocation should silently change the mode the sender saw.
    fn check_permission(&self, current: &crate::web::Permissions) -> Result<(), String> {
        if self.follow_desktop_permission {
            let actual = current.get(self.engine.as_str()).copied();
            if actual.is_none() || actual != self.permission.as_deref() {
                return Err("CCGUI_DESKTOP_PERMISSION_CHANGED".into());
            }
        }
        Ok(())
    }
}

routes! {
    Engine(app) async;

    // engine
    send_message(a: SendMessageArgs) => {
        a.check_permission(&app.state::<crate::AppState>().web.permissions.borrow())?;
        ser(crate::engine::send_message(
            app.state(),
            a.engine,
            a.workspace_path,
            a.session_id,
            a.prompt,
            a.prompt_contributions,
            a.native_compact,
            a.image_paths,
            a.model,
            a.effort,
            a.permission,
            a.provider_id,
            a.run_id,
            remote_computer_use(a.computer_use),
            a.memory_bot,
        )
        .await)
    },
    close_idle_codebuddy(a: SessionIdArgs) =>
        ser(crate::engine::close_idle_codebuddy(app.state(), a.session_id).await),
    prewarm_omp_session(a: PrewarmOmpArgs) =>
        ser(crate::engine::prewarm_omp_session(
            app.state(),
            a.workspace_path,
            a.session_id,
            a.model,
            a.effort,
            a.permission,
            a.provider_id,
            a.memory_bot,
        )
        .await),
    close_omp_session(a: SessionIdArgs) =>
        ser(crate::engine::close_omp_session(app.state(), a.session_id).await),
    interrupt_session(a: SessionIdArgs) =>
        ser(crate::engine::interrupt_session(app.clone(), app.state(), a.session_id).await),
    // The remote UI runs the same orphan sweep over the runs it observes;
    // without this case every silent run there would stay "running".
    live_runs(a: RunIdsArgs) => ser(crate::engine::live_runs(app.state(), a.run_ids).await),
    // Run-status panel: read-only facts about runs the client already
    // observes (timestamps, tool names, retry reasons), same as desktop.
    run_activity(a: RunIdsArgs) => ser(crate::engine::run_activity(a.run_ids).await),
    // The remote UI renders the same AskUserQuestion card as the desktop
    // (events already reach it); without this case its 提交/忽略 buttons
    // failed with `unknown command: answer_question`.
    answer_question(a: AnswerQuestionArgs) =>
        ser(
            crate::engine::answer_question(app.state(), a.session_id, a.request_id, a.answers)
                .await,
        ),
    list_engines => ser(crate::engine::list_engines().await),
    list_engine_models(a: EngineArgs) =>
        ser(
            crate::engine::models::list_engine_models(app.state(), a.engine, a.workspace, a.force)
                .await,
        ),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn following_composer_rejects_stale_or_missing_modes_before_launch() {
        let web = crate::web::WebAccessState::default();
        let mut request: SendMessageArgs = parse_args(serde_json::json!({
            "engine":"codex", "workspacePath":"/work", "prompt":"test",
            "permission":"bypass", "followDesktopPermission":true
        }))
        .unwrap();
        assert!(request.check_permission(&web.permissions.borrow()).is_err());
        let modes = crate::web::composer_permissions;
        assert!(modes("unknown").is_err());
        web.permissions.send_replace(modes("bypass").unwrap());
        let mut phone = web.permissions.subscribe();
        assert!(request.check_permission(&phone.borrow()).is_ok());
        let manual = modes("manual").unwrap();
        assert_eq!(manual["codex"], "manual");
        assert_eq!(manual["agy"], "auto");
        web.permissions.send_replace(manual);
        web.permissions.send_replace(modes("auto").unwrap());
        assert_eq!(phone.borrow_and_update()["codex"], "auto");
        assert_eq!(
            request.check_permission(&phone.borrow()),
            Err("CCGUI_DESKTOP_PERMISSION_CHANGED".into())
        );
        request.permission = None;
        assert!(request.check_permission(&phone.borrow()).is_err());
        request.permission = Some("auto".into());
        assert!(request.check_permission(&phone.borrow()).is_ok());
        request.engine = "unknown".into();
        assert!(request.check_permission(&phone.borrow()).is_err());
    }

    #[test]
    fn remote_send_keeps_old_defaults_and_ignores_driver_requests() {
        let mut raw = serde_json::json!({"engine":"omp","workspacePath":"demo","prompt":"中文🧑‍💻"});
        let old: SendMessageArgs = parse_args(raw.clone()).unwrap();
        assert!(old
            .check_permission(&crate::web::Permissions::new())
            .is_ok());
        assert_eq!(old.prompt, "中文🧑‍💻");
        assert_eq!(old.native_compact, None);
        assert!(old.prompt_contributions.is_empty());
        assert_eq!(old.computer_use, None);
        assert_eq!(old.memory_bot, None);
        raw["nativeCompact"] = Value::Bool(true);
        raw["computerUse"] = Value::Bool(true);
        let requested: SendMessageArgs = parse_args(raw).unwrap();
        assert_eq!(requested.native_compact, Some(true));
        assert_eq!(remote_computer_use(requested.computer_use), None);
    }
}
