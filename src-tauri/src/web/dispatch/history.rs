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
struct DeleteSessionArgs {
    engine: String,
    session_id: String,
    expected: Option<crate::history::reader::DeleteTarget>,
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

routes! {
    History(app) async;

    // history
    list_sessions => ser(crate::history::reader::list_sessions(app.state()).await),
    list_archived_sessions => ser(crate::history::reader::list_archived_sessions(app.state()).await),
    archive_session(a: ArchiveSessionArgs) =>
        ser(crate::history::reader::archive_session(app.state(), a.session).await),
    restore_session(a: EngineSessionArgs) =>
        ser(crate::history::reader::restore_session(app.state(), a.engine, a.session_id).await),
    load_session_page(a: LoadSessionPageArgs) => {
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
    },
    load_session_image(a: LoadSessionImageArgs) =>
        ser(crate::history::reader::load_session_image(a.reference, a.full).await),
    load_remote_session_page(a: LoadRemoteSessionPageArgs) => {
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
    },
    load_all_session_messages(raw: Value) => {
        let messages = load_export_messages(app, &raw).await?;
        export_payload(messages, &raw)
    },
    delete_session(a: DeleteSessionArgs) =>
        ser(crate::history::reader::delete_session(app.state(), a.engine, a.session_id, a.expected).await),
    delete_remote_session(a: DeleteRemoteSessionArgs) =>
        ser(crate::history::reader::delete_remote_session(
            app.state(),
            a.workspace_path,
            a.engine,
            a.session_id,
            a.remote_path,
        )
        .await),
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
            let local: LoadSessionPageArgs = parse_args(raw.clone()).unwrap();
            let remote: LoadRemoteSessionPageArgs = parse_args(raw).unwrap();
            assert_eq!(local.history_revision.as_deref(), Some("revision-3"));
            assert_eq!(remote.history_revision, local.history_revision);
            assert_eq!(remote.before_seq, Some(22));
            assert_eq!(local.before_seq, remote.before_seq);
        }
    }
}
