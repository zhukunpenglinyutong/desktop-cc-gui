use super::Route::History;
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadSessionPageArgs {
    engine: String,
    session_id: String,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: Option<bool>,
    #[serde(alias = "mobileHistoryRevision")]
    history_revision: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadSessionImageArgs {
    reference: String,
    full: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadRemoteSessionPageArgs {
    workspace_path: String,
    engine: String,
    session_id: String,
    remote_path: String,
    limit: Option<usize>,
    before_seq: Option<i64>,
    force_reload: Option<bool>,
    #[serde(alias = "mobileHistoryRevision")]
    history_revision: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteRemoteSessionArgs {
    workspace_path: String,
    engine: String,
    session_id: String,
    remote_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchiveSessionArgs {
    session: crate::history::SessionMeta,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    ListSessions,
    ListArchivedSessions,
    ArchiveSession,
    RestoreSession,
    LoadSessionPage,
    LoadSessionImage,
    LoadRemoteSessionPage,
    LoadAllSessionMessages,
    DeleteSession,
    DeleteRemoteSession,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("list_sessions", History(Action::ListSessions)),
    (
        "list_archived_sessions",
        History(Action::ListArchivedSessions),
    ),
    ("archive_session", History(Action::ArchiveSession)),
    ("restore_session", History(Action::RestoreSession)),
    ("load_session_page", History(Action::LoadSessionPage)),
    ("load_session_image", History(Action::LoadSessionImage)),
    (
        "load_remote_session_page",
        History(Action::LoadRemoteSessionPage),
    ),
    (
        "load_all_session_messages",
        History(Action::LoadAllSessionMessages),
    ),
    ("delete_session", History(Action::DeleteSession)),
    (
        "delete_remote_session",
        History(Action::DeleteRemoteSession),
    ),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // history
        Action::ListSessions => ser(crate::history::reader::list_sessions(app.state()).await),
        Action::ListArchivedSessions => {
            ser(crate::history::reader::list_archived_sessions(app.state()).await)
        }
        Action::ArchiveSession => {
            let a: ArchiveSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::archive_session(app.state(), a.session).await)
        }
        Action::RestoreSession => {
            let a: EngineSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::restore_session(app.state(), a.engine, a.session_id).await)
        }
        Action::LoadSessionPage => {
            let a: LoadSessionPageArgs = parse_args(&raw)?;
            let page = crate::history::reader::load_session_page(
                app.state(),
                a.engine,
                a.session_id,
                a.limit,
                a.before_seq,
                a.force_reload,
            )
            .await?;
            super::super::history_revision::response(
                page,
                a.before_seq,
                a.history_revision.as_deref(),
            )
        }
        Action::LoadSessionImage => {
            let a: LoadSessionImageArgs = parse_args(&raw)?;
            ser(crate::history::reader::load_session_image(a.reference, a.full).await)
        }
        Action::LoadRemoteSessionPage => {
            let a: LoadRemoteSessionPageArgs = parse_args(&raw)?;
            let page = crate::history::reader::load_remote_session_page(
                app.state(),
                a.workspace_path,
                a.engine,
                a.session_id,
                a.remote_path,
                a.limit,
                a.before_seq,
                a.force_reload,
            )
            .await?;
            super::super::history_revision::response(
                page,
                a.before_seq,
                a.history_revision.as_deref(),
            )
        }
        Action::LoadAllSessionMessages => {
            let messages = load_export_messages(app, &raw).await?;
            export_payload(messages, &raw)
        }
        Action::DeleteSession => {
            let a: EngineSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::delete_session(app.state(), a.engine, a.session_id).await)
        }
        Action::DeleteRemoteSession => {
            let a: DeleteRemoteSessionArgs = parse_args(&raw)?;
            ser(crate::history::reader::delete_remote_session(
                app.state(),
                a.workspace_path,
                a.engine,
                a.session_id,
                a.remote_path,
            )
            .await)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_page_loaders_accept_the_legacy_mobile_revision() {
        for key in ["mobileHistoryRevision", "historyRevision"] {
            let mut raw = serde_json::json!({
                "workspacePath":"demo","sessionId":"s","engine":"pi","remotePath":"x",
                "beforeSeq":22
            });
            raw[key] = Value::String("revision-3".into());
            let local: LoadSessionPageArgs = parse_args(&raw).unwrap();
            let remote: LoadRemoteSessionPageArgs = parse_args(&raw).unwrap();
            assert_eq!(local.history_revision.as_deref(), Some("revision-3"));
            assert_eq!(remote.history_revision, local.history_revision);
            assert_eq!(remote.before_seq, Some(22));
            assert_eq!(local.before_seq, remote.before_seq);
        }
    }
}
