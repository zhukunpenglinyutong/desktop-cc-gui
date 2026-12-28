use super::*;

use super::super::omp::omp_connect;

/// Mirror of omp's schema + revision triggers (from omp's auth
/// migrations), so tests exercise the same write path live omp uses.
fn create_omp_db(dir: &std::path::Path) {
    let conn = rusqlite::Connection::open(dir.join("agent.db")).unwrap();
    conn.execute_batch(
            "CREATE TABLE auth_credentials (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                provider TEXT NOT NULL,
                credential_type TEXT NOT NULL,
                data TEXT NOT NULL,
                disabled_cause TEXT DEFAULT NULL,
                identity_key TEXT DEFAULT NULL,
                created_at INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER)),
                updated_at INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER))
            );
            CREATE TABLE auth_change_revision (id INTEGER PRIMARY KEY CHECK (id = 1), revision INTEGER NOT NULL);
            INSERT INTO auth_change_revision (id, revision) VALUES (1, 0);
            CREATE TRIGGER auth_change_revision_auth_credentials_insert AFTER INSERT ON auth_credentials
                BEGIN UPDATE auth_change_revision SET revision = revision + 1 WHERE id = 1; END;
            CREATE TRIGGER auth_change_revision_auth_credentials_delete AFTER DELETE ON auth_credentials
                BEGIN UPDATE auth_change_revision SET revision = revision + 1 WHERE id = 1; END;",
        )
        .unwrap();
}

fn omp_revision(dir: &std::path::Path) -> i64 {
    let conn = rusqlite::Connection::open(dir.join("agent.db")).unwrap();
    conn.query_row(
        "SELECT revision FROM auth_change_revision WHERE id = 1",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn omp_missing_db_lists_all_none_without_creating() {
    let dir = temp_dir("omp-missing");
    let list = omp_list(&dir).unwrap();
    assert!(!list.store.exists);
    assert!(list.providers.iter().all(|p| p.state == "none"));
    assert!(!dir.join("agent.db").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn omp_set_list_delete_roundtrip() {
    let dir = temp_dir("omp-roundtrip");
    create_omp_db(&dir);

    omp_set_api_key(&dir, "openai", "sk-test-openai-123").unwrap();
    assert!(omp_revision(&dir) > 0); // omp's triggers fired
    let list = omp_list(&dir).unwrap();
    assert!(list.store.exists);
    let openai = list.providers.iter().find(|p| p.id == "openai").unwrap();
    assert_eq!(openai.state, "configured");
    assert_eq!(openai.key_source.as_deref(), Some("literal"));

    // Replace: the masked key tracks the new value.
    omp_set_api_key(&dir, "openai", "sk-test-openai-456").unwrap();
    let list = omp_list(&dir).unwrap();
    let openai = list.providers.iter().find(|p| p.id == "openai").unwrap();
    assert!(openai.masked_key.as_deref().unwrap().ends_with("-456"));

    // OAuth rows survive api_key writes and are listed separately.
    let (conn, _) = omp_connect(&dir, false).unwrap();
    conn.execute(
            "INSERT INTO auth_credentials (provider, credential_type, data, identity_key) VALUES ('openai-codex', 'oauth', '{\"access\":\"a\"}', 'k')",
            [],
        )
        .unwrap();
    drop(conn);
    omp_set_api_key(&dir, "openai", "sk-test-openai-789").unwrap();
    let list = omp_list(&dir).unwrap();
    assert_eq!(list.oauth_providers, vec!["openai-codex".to_string()]);

    // Delete removes only api_key rows; oauth-only providers refuse.
    omp_delete_credential(&dir, "openai").unwrap();
    let list = omp_list(&dir).unwrap();
    assert_eq!(
        list.providers
            .iter()
            .find(|p| p.id == "openai")
            .unwrap()
            .state,
        "none"
    );
    assert_eq!(list.oauth_providers, vec!["openai-codex".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn omp_failed_replacement_preserves_key_and_revision() {
    let dir = temp_dir("omp-rollback");
    create_omp_db(&dir);
    omp_set_api_key(&dir, "openai", "fixture-value-old1").unwrap();
    let revision = omp_revision(&dir);
    {
        let (conn, _) = omp_connect(&dir, false).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER refuse_insert BEFORE INSERT ON auth_credentials
                    BEGIN SELECT RAISE(ABORT, 'fixture write failed'); END;",
        )
        .unwrap();
    }
    assert!(omp_set_api_key(&dir, "openai", "fixture-value-new2").is_err());
    let after = omp_revision(&dir);
    let list = omp_list(&dir).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(after, revision);
    let openai = list.providers.iter().find(|p| p.id == "openai").unwrap();
    assert!(openai.masked_key.as_deref().unwrap().ends_with("old1"));
    assert!(!serde_json::to_string(&list)
        .unwrap()
        .contains("fixture-value"));
}
