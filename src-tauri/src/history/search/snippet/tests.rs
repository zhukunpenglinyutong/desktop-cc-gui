use super::*;

#[test]
fn split_marks_tolerates_forged_and_adjacent_markers() {
    let parts = split_marks("a\u{1}b\u{2}c");
    assert_eq!(
        parts,
        vec![
            SnippetPart {
                text: "a".into(),
                marked: false
            },
            SnippetPart {
                text: "b".into(),
                marked: true
            },
            SnippetPart {
                text: "c".into(),
                marked: false
            },
        ]
    );
    // Marker chars already present in content cannot forge highlight
    // state beyond their own toggle.
    let parts = split_marks("\u{1}\u{2}x");
    assert_eq!(
        parts,
        vec![SnippetPart {
            text: "x".into(),
            marked: false
        }]
    );
}

#[test]
fn like_snippet_marks_all_tokens_case_insensitively() {
    let needles = vec![lower_chars("error"), lower_chars("超时")];
    let parts = like_snippet("请求失败：Error 连接超时，重试后仍然 error 不断", &needles);
    let marked: String = parts
        .iter()
        .filter(|p| p.marked)
        .map(|p| p.text.as_str())
        .collect();
    assert!(marked.contains("Error"), "{marked}");
    assert!(marked.contains("超时"), "{marked}");
    assert!(marked.contains("error"), "{marked}");
}
