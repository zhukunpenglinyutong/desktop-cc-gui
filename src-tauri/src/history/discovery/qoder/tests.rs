use super::*;
use crate::history::scanner::tests::{scratch_dir, HomeGuard};

#[test]
fn qoder_project_slug_matches_qodercli_encoding() {
    assert_eq!(
        qoder_encode_project_slug("/Users/foo/bar"),
        "-Users-foo-bar"
    );
    assert_eq!(
        qoder_encode_project_slug("/Users/foo/bar/"),
        "-Users-foo-bar"
    );
    assert_eq!(qoder_encode_project_slug(r"C:\ws\proj"), "C--ws-proj");
    assert_eq!(qoder_encode_project_slug("/"), "-");
    assert_eq!(qoder_encode_project_slug(""), "");
}

#[test]
fn discover_qoder_finds_workspace_sessions_by_slug() {
    let home = scratch_dir("discover-qoder");
    let workspace = home.join("ws").join("proj");
    std::fs::create_dir_all(&workspace).unwrap();
    let slug = qoder_encode_project_slug(&workspace.to_string_lossy());
    let dir = home.join(".qoder").join("projects").join(&slug);
    std::fs::create_dir_all(&dir).unwrap();
    let line = serde_json::json!({"cwd": workspace.to_string_lossy()});
    std::fs::write(dir.join("sess-1.jsonl"), format!("{line}\n")).unwrap();
    std::fs::write(dir.join("notes.txt"), "x").unwrap();

    let _guard = HomeGuard::set(&home);
    let found = discover_qoder(&workspace, crate::engine::qoder::QoderDistribution::Global);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].engine, "qoder");
    assert_eq!(found[0].session_id, "sess-1");
    assert_eq!(found[0].workspace_path, workspace.to_string_lossy());

    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn discover_qoder_cn_reads_the_cn_home() {
    let home = scratch_dir("discover-qoder-cn");
    let workspace = home.join("ws").join("proj");
    std::fs::create_dir_all(&workspace).unwrap();
    let slug = qoder_encode_project_slug(&workspace.to_string_lossy());
    let dir = home.join(".qoder-cn").join("projects").join(&slug);
    std::fs::create_dir_all(&dir).unwrap();
    let line = serde_json::json!({"cwd": workspace.to_string_lossy()});
    std::fs::write(dir.join("sess-cn.jsonl"), format!("{line}\n")).unwrap();

    let _guard = HomeGuard::set(&home);
    let found = discover_qoder(&workspace, crate::engine::qoder::QoderDistribution::Cn);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].engine, "qoder-cn");
    assert_eq!(found[0].session_id, "sess-cn");
    // The CN distribution never reads the Global home.
    assert!(discover_qoder(&workspace, crate::engine::qoder::QoderDistribution::Global).is_empty());

    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn qoder_project_dirs_include_reported_chinese_windows_slug() {
    let base = Path::new("projects");
    let dirs = qoder_project_dirs(
        base,
        Path::new(r"E:\公司\深圳睿服科技\04Project\RFKJ\261015RuiFuOperationsBusiPlat"),
    );
    assert!(dirs
        .iter()
        .any(|dir| dir.path
            == base.join("E------------04Project-RFKJ-261015RuiFuOperationsBusiPlat")));
}

#[test]
fn discover_qoder_accepts_sanitized_and_legacy_dirs_without_duplicates() {
    let home = scratch_dir("qoder-unicode");
    let workspace = home.join("中文 工作区");
    std::fs::create_dir_all(&workspace).unwrap();
    let spelling = workspace.to_string_lossy();
    let sanitized = crate::history::claude_encode_project_path(&spelling);
    let legacy = qoder_encode_project_slug(&spelling);
    assert_ne!(sanitized, legacy);
    let _guard = HomeGuard::set(&home);
    for (distribution, config) in [
        (crate::engine::qoder::QoderDistribution::Global, ".qoder"),
        (crate::engine::qoder::QoderDistribution::Cn, ".qoder-cn"),
    ] {
        let base = home.join(config).join("projects");
        for (slug, id) in [
            (&sanitized, "shared"),
            (&legacy, "shared"),
            (&legacy, "legacy-only"),
        ] {
            let dir = base.join(slug);
            std::fs::create_dir_all(&dir).unwrap();
            let content = if slug == &sanitized {
                serde_json::json!({"cwd": workspace.to_string_lossy()}).to_string()
            } else {
                "{}".to_string()
            };
            std::fs::write(dir.join(format!("{id}.jsonl")), format!("{content}\n")).unwrap();
        }
        let found = discover_qoder(&workspace, distribution);
        let mut ids: Vec<_> = found.iter().map(|file| file.session_id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["legacy-only", "shared"]);
        assert!(found
            .iter()
            .all(|file| file.engine == distribution.engine_id()));
        assert_eq!(
            found
                .iter()
                .find(|file| file.session_id == "shared")
                .unwrap()
                .file_path,
            base.join(&sanitized).join("shared.jsonl")
        );
    }
    std::fs::remove_dir_all(&home).unwrap();
}

#[test]
fn qoder_cwd_cache_rechecks_changed_files_and_skips_unrelated_cwd() {
    let home = scratch_dir("qoder-cwd-cache");
    let frontend = home.join("前端");
    let backend = home.join("后端");
    let bucket = qoder_cli_project_slug(&frontend.to_string_lossy());
    let transcript = home.join("session.jsonl");
    let read = || {
        qoder_transcript_cwd(
            &transcript,
            &bucket,
            &std::fs::metadata(&transcript).unwrap(),
        )
    };
    std::fs::write(&transcript, "{}\n").unwrap();
    assert_eq!(read(), None);
    let text = [
        serde_json::json!({"cwd": "/unrelated"}),
        serde_json::json!({"cwd": backend}),
        serde_json::json!({"cwd": frontend}),
    ]
    .map(|line| line.to_string())
    .join("\n");
    std::fs::write(&transcript, text).unwrap();
    assert_eq!(read().as_deref(), backend.to_str());
    assert_eq!(read().as_deref(), backend.to_str());
    std::fs::remove_dir_all(&home).unwrap();
}

/// 期望值来自 qodercli 1.1.83 的编码函数：按 UTF-16 码元替换非字母数字，
/// 超过 200 个字符时截断并追加对原路径计算的哈希。
#[test]
fn qoder_project_dirs_match_cli_for_astral_and_long_paths() {
    let base = Path::new("projects");
    let cases = [
        (r"C:\".to_string(), "C--".to_string()),
        ("/Users/a/🎉项目".to_string(), "-Users-a-----".to_string()),
        ("/Users/a/𠮷野家".to_string(), "-Users-a-----".to_string()),
        (
            format!("/{}", "a".repeat(199)),
            format!("-{}", "a".repeat(199)),
        ),
        (
            format!("/{}", "a".repeat(200)),
            format!("-{}-84q8za", "a".repeat(199)),
        ),
        (
            format!("/Users/foo/{}proj", "很长的目录名/".repeat(40)),
            format!("-Users-foo-{}-cxtcfr", "-".repeat(189)),
        ),
        (
            format!(r"D:\工作\{}proj", r"很长的目录名\".repeat(40)),
            format!("D{}-41qg6d", "-".repeat(199)),
        ),
    ];
    for (workspace, slug) in cases {
        let dirs = qoder_project_dirs(base, Path::new(&workspace));
        assert!(
            dirs.iter().any(|dir| dir.path == base.join(&slug)),
            "{workspace} should map to {slug}, got {dirs:?}"
        );
    }
}
