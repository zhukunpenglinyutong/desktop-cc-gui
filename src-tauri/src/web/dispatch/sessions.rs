use super::*;

/// 会话分叉：`at` 省略即 tip 分叉（完整轮次末尾）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForkSessionArgs {
    engine: String,
    session_id: String,
    at: Option<crate::engine::fork::ForkAnchor>,
    codex_channel: Option<crate::engine::fork::CodexForkChannel>,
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

routes! {
    Sessions(app) async;

    pin_session(a: PinSessionArgs) =>
        ser(
            crate::history::reader::pin_session(app.state(), a.engine, a.session_id, a.pinned)
                .await,
        ),
    rename_session(a: RenameSessionArgs) =>
        ser(
            crate::history::reader::rename_session(app.state(), a.engine, a.session_id, a.title)
                .await,
        ),
    fork_session(a: ForkSessionArgs) =>
        ser(crate::engine::fork::fork_session(app.state(), a.engine, a.session_id, a.at, a.codex_channel).await),
    remember_session_model(a: RememberModelArgs) =>
        ser(crate::history::reader::remember_session_model(
            app.state(),
            a.engine,
            a.session_id,
            a.model,
        )
        .await),
    remember_session_effort(a: RememberEffortArgs) =>
        ser(crate::history::reader::remember_session_effort(
            app.state(),
            a.engine,
            a.session_id,
            a.effort,
        )
        .await),
    remember_session_provider(a: RememberProviderArgs) =>
        ser(crate::history::reader::remember_session_provider(
            app.state(),
            a.engine,
            a.session_id,
            a.provider_id,
        )
        .await),
    rescan_sessions => {
        crate::history::reader::rescan_sessions(app.state());
        Ok(Value::Null)
    },
    record_accepted_internal_frame(a: RecordAcceptedFrameArgs) =>
        ser(crate::history::reader::record_accepted_internal_frame(
            app.state(),
            a.engine,
            a.session_id,
            a.frame,
            a.workspace_path,
        )
        .await),
    record_accepted_internal_frames(a: RecordAcceptedFramesArgs) =>
        ser(crate::history::reader::record_accepted_internal_frames(
            app.state(),
            a.engine,
            a.session_id,
            a.frames,
            a.workspace_path,
        )
        .await),
}
