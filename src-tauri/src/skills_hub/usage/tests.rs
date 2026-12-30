use super::*;

#[test]
fn matching_prefers_exact_paths_and_never_guesses_ambiguous_aliases() {
    let installed = vec![
        json!({"directory": "one/demo", "name": "same"}),
        json!({"directory": "two\\demo", "name": "same"}),
        json!({"directory": "three/demo", "name": "same"}),
        json!({"directory": "one/leaf", "name": "unique"}),
        json!({"directory": "leaf", "name": "one/demo"}),
        json!({"directory": "nested/only", "name": "leaf"}),
        json!({"directory": "extra", "name": "only"}),
    ];
    let index = InstalledIndex::new(&installed);
    assert_eq!(index.find("DEMO"), None);
    assert_eq!(index.find("same"), None);
    assert_eq!(index.find(" One/Demo "), Some(&installed[0]));
    assert_eq!(index.find("leaf"), Some(&installed[4]));
    assert_eq!(index.find("only"), Some(&installed[5]));
    assert_eq!(index.find("unique"), Some(&installed[3]));
    assert_eq!(index.find("  "), None);
}

#[test]
fn invalid_blocks_do_not_consume_ids_and_anonymous_calls_are_not_deduplicated() {
    let mut seen = HashSet::new();
    let calls = vec![
        json!({"type":"tool_use", "id":"x", "name":"Skill", "input":{"skill":" "}}),
        json!({"type":"tool_use", "id":"x", "name":"Skill", "input":{"skill":"valid"}}),
        json!({"type":"tool_use", "name":"Skill", "input":{"skill":"no-id"}}),
    ];
    assert_eq!(new_skill_calls(&calls, &mut seen), ["valid", "no-id"]);
    assert_eq!(new_skill_calls(&calls, &mut seen), ["no-id"]);
}
