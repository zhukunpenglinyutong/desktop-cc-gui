use super::*;

fn insert_session(db: &crate::db::Db, session_id: &str, updated_at: i64) {
    db.0
            .lock()
            .execute(
                "INSERT INTO sessions(engine, session_id, workspace_path, file_path, file_size, file_mtime_ms, title, updated_at, message_count)
                 VALUES('claude', ?1, '/ws', '/tmp/x.jsonl', 0, 0, '', ?2, 1)",
                rusqlite::params![session_id, updated_at],
            )
            .unwrap();
}

fn insert_message(db: &crate::db::Db, session_id: &str, seq: i64, role: &str, text: &str) {
    db.0
            .lock()
            .execute(
                "INSERT INTO session_messages(engine, session_id, seq, role, text) VALUES('claude', ?1, ?2, ?3, ?4)",
                rusqlite::params![session_id, seq, role, text],
            )
            .unwrap();
}

#[test]
fn fts_matches_chinese_substring_and_marks_it() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    insert_session(&db, "s1", 100);
    insert_message(
        &db,
        "s1",
        1,
        "assistant",
        "So do not commit; report. 已生成 v1.0.5 版本记录，详见更新日志",
    );

    let page = search(&db, "已生成 v1.0.5 版本记录", None, None).unwrap();
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].session_id, "s1");
    assert_eq!(page.total_messages, 1, "corpus count the query ran against");
    assert!(marked_text(&page.hits[0]).contains("已生成"));
    // Substring across punctuation is a trigram strength.
    let page = search(&db, "1.0.5", None, None).unwrap();
    assert_eq!(page.hits.len(), 1);
}

#[test]
fn short_tokens_fall_back_to_like_with_and_semantics() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    insert_session(&db, "s1", 100);
    insert_message(&db, "s1", 1, "user", "帮我提交代码");
    insert_session(&db, "s2", 200);
    insert_message(&db, "s2", 1, "user", "提交过了但没有代码");
    insert_session(&db, "s3", 300);
    insert_message(&db, "s3", 1, "user", "只有提交这个词");

    // 2-char tokens would silently match nothing in trigram FTS.
    let page = search(&db, "提交 代码", None, None).unwrap();
    let ids: Vec<&str> = page.hits.iter().map(|h| h.session_id.as_str()).collect();
    assert_eq!(ids, ["s2", "s1"], "recency order, both tokens required");
    assert_eq!(page.total_messages, 3);
    assert!(page.hits[0]
        .snippet
        .iter()
        .any(|p| p.marked && p.text.contains("提交")));
}

#[test]
fn one_hit_per_session_and_relevance_ties_break_by_recency() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    insert_session(&db, "old", 100);
    insert_message(&db, "old", 1, "user", "搜索目标关键词 first");
    insert_message(&db, "old", 2, "assistant", "搜索目标关键词 second");
    insert_session(&db, "new", 200);
    insert_message(&db, "new", 1, "user", "搜索目标关键词 only");

    // All three matches score identically, so bm25 ties and the
    // updated_at tie-break decides: newest session first.
    let page = search(&db, "搜索目标关键词", None, None).unwrap();
    let ids: Vec<&str> = page.hits.iter().map(|h| h.session_id.as_str()).collect();
    assert_eq!(
        ids,
        ["new", "old"],
        "one row per session, newest first on a tie"
    );
}

#[test]
fn deleting_session_cascades_index_rows() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    insert_session(&db, "s1", 100);
    insert_message(&db, "s1", 1, "user", "删除后不可见的独特内容");
    db.0.lock()
        .execute("DELETE FROM sessions WHERE session_id='s1'", [])
        .unwrap();
    let page = search(&db, "删除后不可见", None, None).unwrap();
    assert!(page.hits.is_empty());
    assert_eq!(page.total_messages, 0, "cascade emptied the corpus too");
    let count: i64 =
        db.0.lock()
            .query_row("SELECT COUNT(*) FROM session_messages", [], |r| r.get(0))
            .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn punctuation_and_wildcards_match_literal_characters_on_both_search_paths() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("app.db")).unwrap();
    insert_session(&db, "punctuation", 100);
    insert_message(
        &db,
        "punctuation",
        1,
        "user",
        r#"版本 "alpha" 100% _ C:\工具"#,
    );
    insert_session(&db, "plain", 200);
    insert_message(&db, "plain", 1, "user", "版本 alpha 100 工具");

    for query in ["%", "_", "\\", r#""alpha""#, "100%"] {
        let page = search(&db, query, None, None).unwrap();
        assert_eq!(page.hits.len(), 1, "{query}");
        assert_eq!(page.hits[0].session_id, "punctuation", "{query}");
        assert!(marked_text(&page.hits[0]).contains(query), "{query}");
    }
    for query in ["  ", "not-in-the-corpus"] {
        let page = search(&db, query, None, None).unwrap();
        assert!(page.hits.is_empty());
        assert!(!page.has_more);
        assert_eq!(page.total_messages, 2);
    }
}
