use super::*;

#[test]
fn path_table_rejects_escape_and_accepts_safe_nested_paths() {
    assert_eq!(
        safe_relative_path("one/two.txt").unwrap(),
        PathBuf::from("one/two.txt")
    );
    for bad in [
        "",
        ".",
        "..",
        "../x",
        "x/../y",
        "/absolute",
        "x\\y",
        "x//y",
        "x/./y",
        "x/",
    ] {
        assert!(safe_relative_path(bad).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn gates_require_installed_enabled_clean_and_permissioned_plugin() {
    let scratch = Scratch::new();
    let state_path = scratch.path("plugins.json");
    let id = "vendor.plugin";
    enabled_state(&state_path, id);
    assert!(authorize(&state_path, id).is_ok());

    let mut state = crate::plugins::state::read_state(&state_path).unwrap();
    state.plugins.get_mut(id).unwrap().enabled = false;
    crate::plugins::state::write_state(&state_path, &state).unwrap();
    assert!(authorize(&state_path, id).unwrap_err().contains("disabled"));

    state.plugins.get_mut(id).unwrap().enabled = true;
    state.plugins.get_mut(id).unwrap().quarantined = true;
    crate::plugins::state::write_state(&state_path, &state).unwrap();
    assert!(authorize(&state_path, id)
        .unwrap_err()
        .contains("quarantined"));

    state.plugins.get_mut(id).unwrap().quarantined = false;
    state.plugins.get_mut(id).unwrap().permissions.clear();
    crate::plugins::state::write_state(&state_path, &state).unwrap();
    assert!(authorize(&state_path, id)
        .unwrap_err()
        .contains("plugin.storage"));
}
