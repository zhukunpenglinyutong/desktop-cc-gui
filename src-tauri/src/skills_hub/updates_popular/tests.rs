use super::*;

#[test]
fn candidates_group_by_case_insensitive_repository_and_branch_in_input_order() {
    let candidates = update_candidates(Registry {
        repos: vec![],
        skills: vec![
            json!({"id":"b","repoOwner":"ORG","repoName":"repo","sourceSignature":"2"}),
            json!({"id":"c","repoOwner":"org","repoName":"repo","repoBranch":"next","sourceSignature":"3"}),
            json!({"id":"a","repoOwner":"org","repoName":"Repo","repoBranch":"MAIN","sourceSignature":"1"}),
            json!({"id":"trash","repoOwner":"org","repoName":"repo","sourceSignature":"4","trashedAt":5}),
            json!({"id":"missing","repoOwner":"org","repoName":"repo"}),
        ],
    });
    assert_eq!(update_fingerprint(&candidates), "a@1|b@2|c@3");
    let groups = group_updates(candidates);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].branch, "main");
    assert_eq!(groups[0].skills[0]["id"], "b");
    assert_eq!(groups[0].skills[1]["id"], "a");
    assert_eq!(groups[1].branch, "next");
}

#[test]
fn popular_merges_case_insensitively_and_preserves_tie_order() {
    let merged = merge_popular(vec![
        Ok(vec![
            json!({"key":"org/repo:demo","installs":1}),
            json!({"key":"two","installs":9}),
        ]),
        Ok(vec![
            json!({"repoOwner":"Org","repoName":"repo","directory":"Demo","installs":9}),
            json!({"key":"org/repo:demo","installs":9}),
            json!({"key":"three","installs":42}),
        ]),
    ])
    .unwrap();
    assert_eq!(merged.len(), 3);
    assert_eq!(merged[0]["key"], "three");
    assert_eq!(merged[1]["directory"], "Demo");
    assert_eq!(merged[2]["key"], "two");
    assert!(matches!(
        merge_popular(vec![Err(SkillError::RateLimited("busy".to_string()))]),
        Err(SkillError::RateLimited(_))
    ));
}

#[test]
fn update_cache_requires_current_fingerprint_payload_type_and_fresh_timestamp() {
    let check = |value: &Value| {
        cache_hit(
            value,
            "fp",
            "checkedAt",
            UPDATE_CACHE_TTL_MS,
            "updates",
            true,
        )
    };
    let mut cached = json!({"fingerprint":"fp","checkedAt":now_ms(),"updates":{}});
    assert!(check(&cached));
    cached["fingerprint"] = json!("old");
    assert!(!check(&cached));
    cached["fingerprint"] = json!("fp");
    cached["updates"] = json!([]);
    assert!(!check(&cached));
    cached["updates"] = json!({});
    cached["checkedAt"] = json!(now_ms() - UPDATE_CACHE_TTL_MS - 1);
    assert!(!check(&cached));
    assert!(parse_search_entry(&json!({"source":"bad"})).is_none());
    assert!(parse_search_entry(&Value::Null).is_none());
    assert!(merge_popular(Vec::new()).unwrap().is_empty());
}
