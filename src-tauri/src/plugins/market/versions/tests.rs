use super::*;

#[test]
fn compute_updates_compares_semver_triples() {
    let entries = [("a", "1.3.0"), ("b", "1.2.0"), ("c", "1.2.0")];
    let installed = [
        ("a".to_string(), "1.2.3".to_string()),
        ("b".to_string(), "1.2.0".to_string()),
        // Uninstalled index rows and unparseable versions never update.
        ("d".to_string(), "9.9.9".to_string()),
        ("c".to_string(), "not-semver".to_string()),
    ];
    let updates = compute_updates(
        entries.iter().map(|(id, v)| (*id, *v)),
        installed.into_iter(),
    );
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].id, "a");
    assert_eq!(updates[0].current_version, "1.2.3");
    assert_eq!(updates[0].latest_version, "1.3.0");
}

#[test]
fn installed_updatable_versions_filters_by_source() {
    let scratch = crate::plugins::test_support::Scratch::new();
    let plugins_dir = scratch.path("plugins");
    crate::plugins::test_support::write_plugin(
        &plugins_dir.join("mkt-plugin"),
        &crate::plugins::test_support::valid_manifest("mkt-plugin"),
    );
    let mut records = HashMap::new();
    let mut marketplace = PluginRecord::fresh("marketplace", 0);
    marketplace.version = "0.0.1".to_string(); // stale record: disk wins
    records.insert("mkt-plugin".to_string(), marketplace);
    records.insert("local-plugin".to_string(), PluginRecord::fresh("local", 0));
    let versions = installed_updatable_versions(&plugins_dir, &records);
    // local joins marketplace; the on-disk manifest version (1.2.3)
    // wins over the stale record, and the directory-less local row
    // falls back to its empty record version. builtin/ai are out.
    assert_eq!(
        versions,
        vec![
            ("local-plugin".to_string(), String::new()),
            ("mkt-plugin".to_string(), "1.2.3".to_string()),
        ]
    );
}
