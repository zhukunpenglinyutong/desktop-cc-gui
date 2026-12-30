use super::*;

#[test]
fn repo_slug_shape_is_strict() {
    assert!(is_valid_repo_slug("owner/repo"));
    assert!(is_valid_repo_slug(
        "zhukunpenglinyutong/ccgui-plugin-react-doctor"
    ));
    assert!(is_valid_repo_slug("a.b/c_d-e"));
    assert!(!is_valid_repo_slug("owner"));
    assert!(!is_valid_repo_slug("owner/repo/extra"));
    assert!(!is_valid_repo_slug("/repo"));
    assert!(!is_valid_repo_slug("owner/"));
    assert!(!is_valid_repo_slug("owner/../evil"));
    assert!(!is_valid_repo_slug("evil.com/owner/repo"));
    assert!(!is_valid_repo_slug("owner/re po"));
}

#[test]
fn screenshot_urls_resolve_against_the_repo_or_pass_through_https() {
    let repo = "owner/ccgui-plugin-demo";
    assert_eq!(
        resolve_asset_url(repo, "docs/screenshot-1.png").as_deref(),
        Some(
            "https://raw.githubusercontent.com/owner/ccgui-plugin-demo/HEAD/docs/screenshot-1.png"
        )
    );
    assert_eq!(
        resolve_asset_url(repo, "./docs/a b.png").as_deref(),
        Some("https://raw.githubusercontent.com/owner/ccgui-plugin-demo/HEAD/docs/a%20b.png")
    );
    assert_eq!(
        resolve_asset_url(repo, "https://example.com/shot.png?v=2").as_deref(),
        Some("https://example.com/shot.png?v=2")
    );
    // Schemes other than https, protocol-relative URLs, absolute paths,
    // traversal, backslashes and whitespace are all dropped.
    assert_eq!(resolve_asset_url(repo, "http://example.com/shot.png"), None);
    assert_eq!(resolve_asset_url(repo, "javascript:alert(1)"), None);
    assert_eq!(resolve_asset_url(repo, "//evil.test/shot.png"), None);
    assert_eq!(resolve_asset_url(repo, "/etc/passwd"), None);
    assert_eq!(resolve_asset_url(repo, "../../outside.png"), None);
    assert_eq!(resolve_asset_url(repo, "docs\\shot.png"), None);
    assert_eq!(resolve_asset_url(repo, ""), None);
    assert_eq!(resolve_asset_url("not-a-slug", "docs/shot.png"), None);
}

#[test]
fn index_detail_icon_is_optional_and_resolves_like_a_screenshot() {
    let detail: IndexDetail =
        serde_json::from_str(r#"{ "id": "demo", "version": "1.0.0", "icon": "docs/icon.png" }"#)
            .expect("index detail with an icon parses");
    assert_eq!(
        detail
            .icon
            .as_deref()
            .and_then(|raw| resolve_asset_url("owner/demo", raw))
            .as_deref(),
        Some("https://raw.githubusercontent.com/owner/demo/HEAD/docs/icon.png")
    );

    // Entries registered before the field existed must keep parsing — a
    // missing icon just means the row falls back to the letter tile.
    let detail: IndexDetail = serde_json::from_str(r#"{ "id": "demo", "version": "1.0.0" }"#)
        .expect("index detail without an icon parses");
    assert_eq!(detail.icon, None);

    // Malformed paths are refused, not rendered.
    assert_eq!(resolve_asset_url("owner/demo", "../icon.png"), None);
}

/// Minimal index row for the featured-merge cases: the merge only reads
/// id + repo (image paths resolve against the latter).
fn cached_entry(id: &str, repo: &str) -> CachedEntry {
    CachedEntry {
        info: MarketPlugin {
            id: id.to_string(),
            repo: repo.to_string(),
            name: id.to_string(),
            description: String::new(),
            author: String::new(),
            tier: "js".to_string(),
            version: "1.0.0".to_string(),
            updated_at: None,
            min_app_version: None,
            sdk_version: None,
            permissions: Vec::new(),
            downloads: None,
            screenshots: Vec::new(),
            icon: None,
        },
        sha256: HashMap::new(),
    }
}

fn featured_row(id: &str, image: Option<&str>) -> FeaturedRow {
    FeaturedRow {
        id: id.to_string(),
        tagline: Some(format!("{id} 的一句话")),
        note: None,
        image: image.map(str::to_string),
    }
}

#[test]
fn featured_json_parses_camel_case_and_tolerates_missing_fields() {
    let rows: Vec<FeaturedRow> = serde_json::from_str(
        r#"[
          { "id": "a", "tagline": "一句话", "note": "推荐语", "image": "docs/cover.png", "extra": 1 },
          { "id": "b" }
        ]"#,
    )
    .expect("featured.json parses");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].image.as_deref(), Some("docs/cover.png"));
    // Unknown keys are ignored, and a copy-less row still parses: the UI
    // falls back to the index description and the plugin's own art.
    assert_eq!(rows[1].tagline, None);
    assert_eq!(rows[1].note, None);
    assert_eq!(rows[1].image, None);
}

#[test]
fn featured_rows_drop_ids_the_index_does_not_carry() {
    let entries = vec![cached_entry("known", "owner/known")];
    let rows = vec![featured_row("known", None), featured_row("ghost", None)];
    let merged = merge_featured(&rows, &entries);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].id, "known");
}

#[test]
fn featured_images_resolve_against_the_plugin_repo() {
    let entries = vec![cached_entry("known", "owner/known")];
    let rows = vec![
        featured_row("known", Some("docs/cover.png")),
        featured_row("known", Some("https://cdn.test/cover.png")),
        featured_row("known", Some("http://cdn.test/cover.png")),
    ];
    let merged = merge_featured(&rows, &entries);
    // 去重：同一 id 只留第一条，所以后面两条只用于断言解析规则本身
    assert_eq!(merged.len(), 1);
    assert_eq!(
        merged[0].image.as_deref(),
        Some("https://raw.githubusercontent.com/owner/known/HEAD/docs/cover.png")
    );
    assert_eq!(
        resolve_asset_url("owner/known", "https://cdn.test/cover.png").as_deref(),
        Some("https://cdn.test/cover.png")
    );
    assert_eq!(
        resolve_asset_url("owner/known", "http://cdn.test/cover.png"),
        None
    );
}

#[test]
fn featured_rows_are_deduplicated_and_capped() {
    let ids: Vec<String> = (0..MAX_FEATURED_ROWS + 3)
        .map(|i| format!("p{i}"))
        .collect();
    let entries: Vec<CachedEntry> = ids
        .iter()
        .map(|id| cached_entry(id, &format!("owner/{id}")))
        .collect();
    let mut rows: Vec<FeaturedRow> = ids.iter().map(|id| featured_row(id, None)).collect();
    rows.insert(1, featured_row("p0", None)); // 重复项：只保留第一次出现的位置
    let merged = merge_featured(&rows, &entries);
    assert_eq!(merged.len(), MAX_FEATURED_ROWS);
    assert_eq!(merged[0].id, "p0");
    assert_eq!(merged[1].id, "p1");
}

#[test]
fn featured_copy_is_trimmed_and_control_characters_are_refused() {
    let entries = vec![cached_entry("known", "owner/known")];
    let mut row = featured_row("known", None);
    row.tagline = Some("  一句话  ".to_string());
    row.note = Some("   ".to_string());
    let merged = merge_featured(&[row], &entries);
    assert_eq!(merged[0].tagline.as_deref(), Some("一句话"));
    // 纯空白与含控制字符的文案都当“没有”，不把噪声渲染进轮播
    assert_eq!(merged[0].note, None);

    let mut row = featured_row("known", None);
    row.tagline = Some("bad\u{7}copy".to_string());
    row.note = Some("ok".to_string());
    let merged = merge_featured(&[row], &entries);
    assert_eq!(merged[0].tagline, None);
    assert_eq!(merged[0].note.as_deref(), Some("ok"));
}

#[test]
fn index_detail_update_time_is_optional() {
    let detail: IndexDetail = serde_json::from_str(
        r#"{ "id": "demo", "version": "1.0.0", "updatedAt": "2026-09-20T08:30:00Z" }"#,
    )
    .expect("index detail with a timestamp parses");
    assert_eq!(detail.updated_at.as_deref(), Some("2026-09-20T08:30:00Z"));

    // Entries registered before the field existed must keep parsing: the
    // whole row is dropped otherwise, timestamp or not.
    let detail: IndexDetail = serde_json::from_str(r#"{ "id": "demo", "version": "1.0.0" }"#)
        .expect("index detail without a timestamp parses");
    assert_eq!(detail.updated_at, None);
}

#[test]
fn readme_cache_returns_exact_text_only_for_the_requested_plugin() {
    let id = "test.cache-only";
    readme_cache_put(id, "local readme".to_string());
    assert_eq!(readme_cache_get(id).as_deref(), Some("local readme"));
    assert_eq!(readme_cache_get("test.other"), None);
}
