use super::super::{grant_root_in, tests::Scratch};
use super::*;

#[test]
fn decodes_gbk_and_preserves_encoding_when_saving() {
    let source = [0xD6, 0xD0, 0xCE, 0xC4];
    let (text, encoding, bom, decode_error, _) = decode_text(&source, None, true).unwrap();
    assert_eq!(text, "中文");
    assert_eq!(encoding.name(), "gbk");
    assert!(!bom);
    assert!(!decode_error);
    assert_eq!(
        encode_text(&text, encoding.name(), bom, None)
            .unwrap()
            .as_slice(),
        &source
    );
}

#[test]
fn detects_utf8_bom_and_preserves_it_on_save() {
    let source = [0xEF, 0xBB, 0xBF, b'h', b'i'];
    let (text, encoding, bom, decode_error, _) = decode_text(&source, None, true).unwrap();
    assert_eq!(text, "hi");
    assert_eq!(encoding.name(), "utf-8");
    assert!(bom);
    assert!(!decode_error);
    assert_eq!(
        encode_text(&text, encoding.name(), bom, None)
            .unwrap()
            .as_slice(),
        &source
    );
}

#[test]
fn requested_encoding_overrides_automatic_detection() {
    let source = [0xD6, 0xD0, 0xCE, 0xC4];
    let (text, encoding, _, decode_error, _) = decode_text(&source, Some("utf-8"), true).unwrap();
    assert_eq!(encoding.name(), "utf-8");
    assert!(decode_error);
    assert!(text.contains('\u{FFFD}'));
}

#[test]
fn rejects_gbk_save_when_text_has_unrepresentable_characters() {
    assert_eq!(
        encode_text("中文🛠", "gbk", false, None).unwrap_err(),
        "file_encoding_unrepresentable:1:🛠"
    );
}

#[test]
fn preserves_crlf_when_saving_editor_text() {
    let source = b"first\r\nsecond\r\n";
    let (text, _, _, _, line_ending) = decode_text(source, None, true).unwrap();
    assert_eq!(line_ending, "crlf");
    assert_eq!(
        encode_text(&text, "utf-8", false, Some(line_ending))
            .unwrap()
            .as_slice(),
        source
    );
}

#[test]
fn truncated_utf8_cut_mid_character_stays_utf8() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    let workspace = Scratch::new();
    grant_root_in(&db, &workspace.0.to_string_lossy()).unwrap();
    for pad in 0..3 {
        let mut source = vec![b'a'; pad];
        while source.len() <= MAX_READ_BYTES {
            source.extend_from_slice("这是一份普通的中文说明文档内容".as_bytes());
        }
        let path = workspace.0.join(format!("big-{pad}.md"));
        std::fs::write(&path, source).unwrap();
        let content = read_file_blocking(&db, path.to_str().unwrap(), None).unwrap();
        assert!(content.truncated, "pad {pad}");
        assert_eq!(content.encoding.as_deref(), Some("utf-8"), "pad {pad}");
        assert!(!content.decode_error, "pad {pad}");
        let text = content.text.unwrap();
        assert!(text.contains("这是一份普通的中文说明文档内容"), "pad {pad}");
        assert!(!text.contains('\u{FFFD}'), "pad {pad}");
    }
}

#[test]
fn truncated_gbk_is_still_detected_as_gbk() {
    let scratch = Scratch::new();
    let db = crate::db::Db::open_at(&scratch.0.join("test.db")).unwrap();
    let workspace = Scratch::new();
    grant_root_in(&db, &workspace.0.to_string_lossy()).unwrap();
    let encoded = GBK.encode("这是一份普通的中文说明文档内容").0;
    // pad 1 makes the byte cap land between the two bytes of a character.
    for pad in 0..2 {
        let mut source = vec![b'a'; pad];
        while source.len() <= MAX_READ_BYTES {
            source.extend_from_slice(&encoded);
        }
        let path = workspace.0.join(format!("big-gbk-{pad}.txt"));
        std::fs::write(&path, source).unwrap();
        let content = read_file_blocking(&db, path.to_str().unwrap(), None).unwrap();
        assert!(content.truncated, "pad {pad}");
        assert_eq!(content.encoding.as_deref(), Some("gbk"), "pad {pad}");
        assert!(!content.decode_error, "pad {pad}");
        let text = content.text.unwrap();
        assert!(
            text[pad..].starts_with("这是一份普通的中文说明文档内容"),
            "pad {pad}"
        );
        assert!(!text.contains('\u{FFFD}'), "pad {pad}");
    }
}

#[test]
fn gbk_bytes_that_cannot_be_written_back_identically_are_read_only() {
    // GB18030 four-byte sequence, A2E3 (saved back as 80) and A3A0 (saved back as A1A1).
    for source in [&[0x81, 0x30, 0x81, 0x30][..], &[0xA2, 0xE3], &[0xA3, 0xA0]] {
        let (_, encoding, _, decode_error, _) = decode_text(source, Some("gbk"), true).unwrap();
        assert_eq!(encoding.name(), "gbk");
        assert!(decode_error, "{source:02X?}");
    }
}

#[test]
fn gbk_refusal_counts_cr_and_crlf_lines() {
    assert_eq!(
        encode_text("一\n二\n三✓\n", "gbk", false, Some("cr")).unwrap_err(),
        "file_encoding_unrepresentable:3:✓"
    );
    assert_eq!(
        encode_text("一\n二✓\n", "gbk", false, Some("crlf")).unwrap_err(),
        "file_encoding_unrepresentable:2:✓"
    );
}

#[test]
fn manual_gbk_does_not_follow_a_utf8_bom() {
    let mut source = vec![0xEF, 0xBB, 0xBF];
    source.extend_from_slice("中文\n".as_bytes());
    let (text, encoding, bom, _, _) = decode_text(&source, Some("gbk"), true).unwrap();
    assert_eq!(encoding.name(), "gbk");
    assert!(!bom);
    assert_eq!(text, GBK.decode_without_bom_handling(&source).0);
}

#[test]
fn utf16_bom_is_not_decoded_and_labelled_as_gbk() {
    let mut source = vec![0xFF, 0xFE];
    for unit in "中文内容".encode_utf16() {
        source.extend_from_slice(&unit.to_le_bytes());
    }
    let (text, _, _, decode_error, _) = decode_text(&source, None, true).unwrap();
    assert_ne!(text, "中文内容");
    assert!(decode_error);
}

#[test]
fn gbk_refusal_names_the_offending_character_and_line() {
    let error = encode_text("第一行\n第二行✓\n", "gbk", false, None).unwrap_err();
    assert_eq!(error, "file_encoding_unrepresentable:2:✓");
}

#[test]
fn missing_line_ending_preserves_input_bytes() {
    let source = "first\r\nsecond\rthird\n";
    assert_eq!(
        encode_text(source, "utf-8", false, None).unwrap(),
        source.as_bytes()
    );
}
