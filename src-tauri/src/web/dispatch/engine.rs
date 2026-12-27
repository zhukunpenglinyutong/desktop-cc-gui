use super::Route::Engine;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    SendMessage,
    CloseIdleCodebuddy,
    PrewarmOmpSession,
    CloseOmpSession,
    InterruptSession,
    LiveRuns,
    RunActivity,
    AnswerQuestion,
    ListEngines,
    ListEngineModels,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("send_message", Engine(Action::SendMessage)),
    ("close_idle_codebuddy", Engine(Action::CloseIdleCodebuddy)),
    ("prewarm_omp_session", Engine(Action::PrewarmOmpSession)),
    ("close_omp_session", Engine(Action::CloseOmpSession)),
    ("interrupt_session", Engine(Action::InterruptSession)),
    ("live_runs", Engine(Action::LiveRuns)),
    ("run_activity", Engine(Action::RunActivity)),
    ("answer_question", Engine(Action::AnswerQuestion)),
    ("list_engines", Engine(Action::ListEngines)),
    ("list_engine_models", Engine(Action::ListEngineModels)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // engine
        Action::SendMessage => {
            let a: SendMessageArgs = parse_args(&raw)?;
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
        }
        Action::CloseIdleCodebuddy => {
            let a: SessionIdArgs = parse_args(&raw)?;
            ser(crate::engine::close_idle_codebuddy(app.state(), a.session_id).await)
        }
        Action::PrewarmOmpSession => {
            let a: PrewarmOmpArgs = parse_args(&raw)?;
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
            .await)
        }
        Action::CloseOmpSession => {
            let a: SessionIdArgs = parse_args(&raw)?;
            ser(crate::engine::close_omp_session(app.state(), a.session_id).await)
        }
        Action::InterruptSession => {
            let a: SessionIdArgs = parse_args(&raw)?;
            ser(crate::engine::interrupt_session(app.clone(), app.state(), a.session_id).await)
        }
        // The remote UI runs the same orphan sweep over the runs it observes;
        // without this case every silent run there would stay "running".
        Action::LiveRuns => {
            let a: RunIdsArgs = parse_args(&raw)?;
            ser(crate::engine::live_runs(app.state(), a.run_ids).await)
        }
        // Run-status panel: read-only facts about runs the client already
        // observes (timestamps, tool names, retry reasons), same as desktop.
        Action::RunActivity => {
            let a: RunIdsArgs = parse_args(&raw)?;
            ser(crate::engine::run_activity(a.run_ids).await)
        }
        // The remote UI renders the same AskUserQuestion card as the desktop
        // (events already reach it); without this case its 提交/忽略 buttons
        // failed with `unknown command: answer_question`.
        Action::AnswerQuestion => {
            let a: AnswerQuestionArgs = parse_args(&raw)?;
            ser(
                crate::engine::answer_question(app.state(), a.session_id, a.request_id, a.answers)
                    .await,
            )
        }
        Action::ListEngines => ser(crate::engine::list_engines().await),
        Action::ListEngineModels => {
            let a: EngineArgs = parse_args(&raw)?;
            ser(crate::engine::models::list_engine_models(
                app.state(),
                a.engine,
                a.workspace,
                a.force,
            )
            .await)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_send_keeps_old_defaults_and_ignores_driver_requests() {
        let mut raw = serde_json::json!({"engine":"omp","workspacePath":"demo","prompt":"中文🧑‍💻"});
        let old: SendMessageArgs = parse_args(&raw).unwrap();
        assert_eq!(old.prompt, "中文🧑‍💻");
        assert_eq!(old.native_compact, None);
        assert!(old.prompt_contributions.is_empty());
        assert_eq!(old.computer_use, None);
        assert_eq!(old.memory_bot, None);
        raw["nativeCompact"] = Value::Bool(true);
        raw["computerUse"] = Value::Bool(true);
        let requested: SendMessageArgs = parse_args(&raw).unwrap();
        assert_eq!(requested.native_compact, Some(true));
        assert_eq!(remote_computer_use(requested.computer_use), None);
    }
}
