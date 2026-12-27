use super::Route::Sessions;
use super::*;

/// 会话分叉：`at` 省略即 tip 分叉（完整轮次末尾）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForkSessionArgs {
    engine: String,
    session_id: String,
    at: Option<crate::engine::fork::ForkAnchor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordAcceptedFrameArgs {
    engine: String,
    session_id: String,
    frame: String,
    workspace_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordAcceptedFramesArgs {
    engine: String,
    session_id: String,
    frames: Vec<String>,
    workspace_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinSessionArgs {
    engine: String,
    session_id: String,
    pinned: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameSessionArgs {
    engine: String,
    session_id: String,
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RememberModelArgs {
    engine: String,
    session_id: String,
    model: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RememberEffortArgs {
    engine: String,
    session_id: String,
    effort: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RememberProviderArgs {
    engine: String,
    session_id: String,
    provider_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    PinSession,
    RenameSession,
    ForkSession,
    RememberSessionModel,
    RememberSessionEffort,
    RememberSessionProvider,
    RescanSessions,
    RecordAcceptedInternalFrame,
    RecordAcceptedInternalFrames,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("pin_session", Sessions(Action::PinSession)),
    ("rename_session", Sessions(Action::RenameSession)),
    ("fork_session", Sessions(Action::ForkSession)),
    (
        "remember_session_model",
        Sessions(Action::RememberSessionModel),
    ),
    (
        "remember_session_effort",
        Sessions(Action::RememberSessionEffort),
    ),
    (
        "remember_session_provider",
        Sessions(Action::RememberSessionProvider),
    ),
    ("rescan_sessions", Sessions(Action::RescanSessions)),
    (
        "record_accepted_internal_frame",
        Sessions(Action::RecordAcceptedInternalFrame),
    ),
    (
        "record_accepted_internal_frames",
        Sessions(Action::RecordAcceptedInternalFrames),
    ),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        Action::PinSession => {
            let a: PinSessionArgs = parse_args(&raw)?;
            ser(
                crate::history::reader::pin_session(app.state(), a.engine, a.session_id, a.pinned)
                    .await,
            )
        }
        Action::RenameSession => {
            let a: RenameSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::rename_session(
                app.state(),
                a.engine,
                a.session_id,
                a.title,
            )
            .await)
        }
        Action::ForkSession => {
            let a: ForkSessionArgs = parse_args(&raw)?;
            ser(crate::engine::fork::fork_session(app.state(), a.engine, a.session_id, a.at).await)
        }
        Action::RememberSessionModel => {
            let a: RememberModelArgs = parse_args(&raw)?;
            ser(crate::history::reader::remember_session_model(
                app.state(),
                a.engine,
                a.session_id,
                a.model,
            )
            .await)
        }
        Action::RememberSessionEffort => {
            let a: RememberEffortArgs = parse_args(&raw)?;
            ser(crate::history::reader::remember_session_effort(
                app.state(),
                a.engine,
                a.session_id,
                a.effort,
            )
            .await)
        }
        Action::RememberSessionProvider => {
            let a: RememberProviderArgs = parse_args(&raw)?;
            ser(crate::history::reader::remember_session_provider(
                app.state(),
                a.engine,
                a.session_id,
                a.provider_id,
            )
            .await)
        }
        Action::RescanSessions => {
            crate::history::reader::rescan_sessions(app.state());
            Ok(Value::Null)
        }
        Action::RecordAcceptedInternalFrame => {
            let a: RecordAcceptedFrameArgs = parse_args(&raw)?;
            ser(crate::history::reader::record_accepted_internal_frame(
                app.state(),
                a.engine,
                a.session_id,
                a.frame,
                a.workspace_path,
            )
            .await)
        }
        Action::RecordAcceptedInternalFrames => {
            let a: RecordAcceptedFramesArgs = parse_args(&raw)?;
            ser(crate::history::reader::record_accepted_internal_frames(
                app.state(),
                a.engine,
                a.session_id,
                a.frames,
                a.workspace_path,
            )
            .await)
        }
    }
}
