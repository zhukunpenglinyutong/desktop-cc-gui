use super::*;

#[test]
fn lifecycle_defaults_to_detached() {
    // Default must stay detached: usage-stats' tokentracker service
    // relies on fire-and-forget spawns that outlive the host.
    assert_eq!(parse_lifecycle("p", None).unwrap(), Lifecycle::Detached);
    assert_eq!(
        parse_lifecycle("p", Some("detached")).unwrap(),
        Lifecycle::Detached
    );
    assert_eq!(
        parse_lifecycle("p", Some("plugin")).unwrap(),
        Lifecycle::Plugin
    );
}

#[test]
fn lifecycle_rejects_unknown_values() {
    let error = parse_lifecycle("usage-stats", Some("forever")).unwrap_err();
    assert!(error.contains("usage-stats"), "{error}");
    assert!(error.contains("forever"), "{error}");
}

// One test for the whole registry: kill_all drains every plugin's entry,
// so splitting these across tests would race under parallel test runs.
#[tokio::test]
async fn tracked_children_kill_semantics() {
    register_tracked_child("ccgui-test-lifecycle-a", spawn_test_sleeper());
    register_tracked_child("ccgui-test-lifecycle-a", spawn_test_sleeper());
    register_tracked_child("ccgui-test-lifecycle-b", spawn_test_sleeper());

    // Kills every child of the named plugin and reports the count.
    assert_eq!(kill_tracked_children("ccgui-test-lifecycle-a"), 2);
    // Registry entry is cleared; a second kill finds nothing.
    assert_eq!(kill_tracked_children("ccgui-test-lifecycle-a"), 0);
    // A plugin can never reach another plugin's children.
    assert!(tracked_children()
        .lock()
        .contains_key("ccgui-test-lifecycle-b"));
    assert_eq!(kill_tracked_children("ccgui-test-lifecycle-b"), 1);
    // Plugin that never spawned: nothing to kill, no error.
    assert_eq!(kill_tracked_children("ccgui-test-lifecycle-none"), 0);
    assert!(tracked_children().lock().is_empty());

    // kill_all (app-exit hook) drains every plugin's children at once.
    register_tracked_child("ccgui-test-lifecycle-x", spawn_test_sleeper());
    register_tracked_child("ccgui-test-lifecycle-y", spawn_test_sleeper());
    kill_all_tracked_children();
    assert!(tracked_children().lock().is_empty());
}
