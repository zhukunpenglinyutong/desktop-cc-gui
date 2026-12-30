use super::*;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ccgui-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// dsh 的分支产物是目录 + 里面的转录本：回滚必须把目录一起删掉，否则那个
/// `session-<uuid>` 一直被占着（下次同 id 复用会撞上"目录已被占用"）。
#[test]
fn dsh_rollback_removes_the_branch_directory_too() {
    let dir = temp_dir("dsh-rollback");
    let branch = dir.join("session-3f7a1c2e-9b44-4d18-8a55-6c0d2e7b91af");
    std::fs::create_dir_all(&branch).unwrap();
    let written = branch.join("session.v4.jsonl.zstd");
    std::fs::write(&written, b"x").unwrap();

    cleanup_fork_artifact("dsh", &written);

    assert!(!written.exists(), "转录本应被删掉");
    assert!(!branch.exists(), "分支目录应被删掉");
    assert!(dir.exists(), "上层目录不是我们的，不该动");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 单文件引擎（Claude / Codex）只删文件，不碰上层目录——那是引擎的会话目录，
/// 里面还有别的会话。
#[test]
fn rollback_for_file_only_engines_keeps_the_engine_directory() {
    let dir = temp_dir("claude-rollback");
    let written = dir.join("8a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d.jsonl");
    std::fs::write(&written, b"x").unwrap();

    cleanup_fork_artifact("claude", &written);

    assert!(!written.exists());
    assert!(dir.exists(), "引擎会话目录不属于本次分叉，不能删");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 非 UTF-8 的行必须**原样搬过去**：`BufRead::lines()` 遇到它会直接报错，
/// 与"坏行不使整个分叉失败"的契约相反。
#[test]
fn a_non_utf8_line_is_copied_verbatim_instead_of_failing_the_fork() {
    let dir = temp_dir("bad-utf8");
    let source = dir.join("source.jsonl");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"{\"type\":\"x\"}\n");
    bytes.extend_from_slice(&[0xFF, 0xFE, b'\n']); // 非法 UTF-8 的一行
    bytes.extend_from_slice(b"\n"); // 空行：不写出去
    bytes.extend_from_slice(b"{\"type\":\"y\"}\n");
    std::fs::write(&source, &bytes).unwrap();

    let dest = dir.join("branch.jsonl");
    copy_plain_jsonl_prefix("claude", &source, &dest, usize::MAX, |_| false).unwrap();

    let mut expected = Vec::new();
    expected.extend_from_slice(b"{\"type\":\"x\"}\n");
    expected.extend_from_slice(&[0xFF, 0xFE, b'\n']);
    expected.extend_from_slice(b"{\"type\":\"y\"}\n");
    assert_eq!(std::fs::read(&dest).unwrap(), expected);
    let _ = std::fs::remove_dir_all(&dir);
}
