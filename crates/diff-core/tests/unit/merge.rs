//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

fn utf16_bytes(text: &str, little_endian: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in text.encode_utf16() {
        if little_endian {
            out.extend_from_slice(&unit.to_le_bytes());
        } else {
            out.extend_from_slice(&unit.to_be_bytes());
        }
    }
    out
}

#[test]
fn merge_text_accepts_bomless_utf16_inputs_with_nul_bytes() {
    let base = utf16_bytes("a\nb\nc\n", true);
    let left = utf16_bytes("A\nb\nc\n", true);
    let right = utf16_bytes("a\nb\nC\n", true);
    assert!(base.contains(&0));
    let result = merge_text(&base, &left, &right);
    assert!(result.clean);
    assert_eq!(result.text, "A\nb\nC\n");

    let base = utf16_bytes("a\r\nb\r\nc\r\n", false);
    let left = utf16_bytes("a\r\n LEFT\r\nc\r\n", false);
    let right = utf16_bytes("a\r\nb\r\nc\r\n", false);
    let result = merge_text(&base, &left, &right);
    assert!(result.clean);
    assert_eq!(result.text, "a\r\n LEFT\r\nc\r\n");
}

#[test]
fn merge_files_accepts_bomless_utf16_and_rejects_binary() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.unknownext");
    let left = dir.path().join("left.unknownext");
    let right = dir.path().join("right.unknownext");
    std::fs::write(&base, utf16_bytes("a\nb\nc\n", true)).unwrap();
    std::fs::write(&left, utf16_bytes("A\nb\nc\n", false)).unwrap();
    std::fs::write(&right, utf16_bytes("a\nb\nC\n", false)).unwrap();

    let result = merge_files(&base, &left, &right).unwrap();
    assert!(result.clean);
    assert_eq!(result.text, "A\nb\nC\n");

    let binary = dir.path().join("binary");
    std::fs::write(&binary, [0u8, 1, 2, 3]).unwrap();
    let error = merge_files(&base, &binary, &right).unwrap_err();
    assert!(error.to_string().contains("binary"), "{error}");

    let invalid_utf16 = dir.path().join("invalid");
    std::fs::write(&invalid_utf16, [b'h', 0, b'i', 0, 0]).unwrap();
    let error = merge_files(&base, &invalid_utf16, &right).unwrap_err();
    assert!(error.to_string().contains("binary"), "{error}");
}
