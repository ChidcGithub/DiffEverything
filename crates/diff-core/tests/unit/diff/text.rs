//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn counts_insertions_and_deletions() {
    let diff = compare_text("a\nb\nc\n", "a\nB\nc\nd\n", 3, 100);
    assert_eq!(diff.added_lines, 2);
    assert_eq!(diff.removed_lines, 1);
    assert_eq!(diff.hunks.len(), 1);
}

#[test]
fn common_prefix_and_suffix_keep_original_line_numbers() {
    let mut left = String::new();
    let mut right = String::new();
    for index in 0..100 {
        let value = if index == 50 {
            "old-value".to_string()
        } else {
            format!("line-{index}")
        };
        left.push_str(&value);
        left.push('\n');
        let value = if index == 50 {
            "new-value".to_string()
        } else {
            format!("line-{index}")
        };
        right.push_str(&value);
        right.push('\n');
    }
    let diff = compare_text(&left, &right, 3, 100);
    assert_eq!(diff.hunks.len(), 1);
    assert_eq!(diff.hunks[0].old_start, 48);
    assert_eq!(diff.hunks[0].new_start, 48);
    assert!(
        diff.hunks[0]
            .lines
            .iter()
            .any(|line| line.old_lineno == Some(51))
    );
}

#[test]
fn zero_length_ranges_point_before_the_edit() {
    // Insertion after the first line: `-1,0 +2,1`, not `-2,0`.
    let diff = compare_text("a\nb\n", "a\nX\nb\n", 0, 100);
    assert_eq!(diff.hunks.len(), 1);
    assert_eq!(diff.hunks[0].old_start, 1);
    assert_eq!(diff.hunks[0].old_len, 0);
    assert_eq!(diff.hunks[0].new_start, 2);

    // Deletion of the first line: `-1,1 +0,0`, not `+1,0`.
    let diff = compare_text("a\nb\n", "b\n", 0, 100);
    assert_eq!(diff.hunks.len(), 1);
    assert_eq!(diff.hunks[0].old_start, 1);
    assert_eq!(diff.hunks[0].new_start, 0);
    assert_eq!(diff.hunks[0].new_len, 0);
}

#[test]
fn huge_context_still_reports_changes() {
    // `--context` accepts any usize. Values close to usize::MAX used to wrap
    // the context-expanded line range and produce an empty diff (false EQUAL).
    let diff = compare_text("a\nb\n", "a\nB\n", usize::MAX, 100);
    assert_eq!(diff.added_lines, 1);
    assert_eq!(diff.removed_lines, 1);
    assert_eq!(diff.hunks.len(), 1);
    assert!(diff.hunks[0].lines.iter().any(|line| line.text == "b"));
    assert!(diff.hunks[0].lines.iter().any(|line| line.text == "B"));
}

#[test]
fn equal_text_has_no_hunks() {
    let diff = compare_text("same\n", "same\n", 3, 100);
    assert_eq!(diff.added_lines, 0);
    assert_eq!(diff.removed_lines, 0);
    assert!(diff.hunks.is_empty());
}

#[test]
fn can_ignore_whitespace_and_case() {
    let left = "Hello\n    value = 1\n";
    let right = "hello\n\tvalue = 1\n";
    let diff = compare_text_options(left, right, 3, 100, true, true);
    assert_eq!(diff.added_lines, 0);
    assert_eq!(diff.removed_lines, 0);

    let diff = compare_text_options(left, right, 3, 100, false, false);
    assert!(diff.added_lines > 0 || diff.removed_lines > 0);
}

#[test]
fn keeps_original_text_when_normalizing() {
    let left = "Keep Case\nvalue = 1\n";
    let right = "keep case\nvalue = 2\n";
    let diff = compare_text_options(left, right, 3, 100, false, true);
    let hunk = &diff.hunks[0];
    assert!(
        hunk.lines
            .iter()
            .any(|line| line.tag == TextTag::Equal && line.text == "Keep Case")
    );
}

#[test]
fn annotates_changed_words() {
    let diff = compare_text("let value = 1;\n", "let value = 2;\n", 3, 100);
    let hunk = &diff.hunks[0];
    let deleted = hunk
        .lines
        .iter()
        .find(|line| line.tag == TextTag::Delete)
        .unwrap();
    let inserted = hunk
        .lines
        .iter()
        .find(|line| line.tag == TextTag::Insert)
        .unwrap();
    assert!(
        deleted
            .spans
            .iter()
            .any(|span| span.changed && span.text.contains('1'))
    );
    assert!(
        inserted
            .spans
            .iter()
            .any(|span| span.changed && span.text.contains('2'))
    );
}

#[test]
fn decodes_utf16le_bom() {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in "hello".encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let decoded = decode_text(&bytes);
    assert_eq!(decoded.text, "hello");
    assert_eq!(decoded.encoding, "UTF-16LE");
}

#[test]
fn byte_difference_ratio_averages_both_sides() {
    assert!((byte_difference_ratio("abcd", "ab") - 0.75).abs() < 0.001);
    assert!((byte_difference_ratio("same", "same") - 0.0).abs() < 0.001);
    assert!((byte_difference_ratio("", "x") - 1.0).abs() < 0.001);
    assert!((byte_difference_ratio("", "") - 0.0).abs() < 0.001);
}

#[test]
fn splits_cr_only_and_mixed_line_endings() {
    let diff = compare_text("a\rb\rc\r", "a\rB\rc\r", 3, 100);
    assert_eq!(diff.left_lines, 3);
    assert_eq!(diff.right_lines, 3);
    assert_eq!(diff.added_lines, 1);
    assert_eq!(diff.removed_lines, 1);
    assert!(diff.left_final_newline);
    assert!(diff.right_final_newline);
    let deleted = diff.hunks[0]
        .lines
        .iter()
        .find(|line| line.tag == TextTag::Delete)
        .unwrap();
    assert_eq!(deleted.text, "b");
    assert_eq!(deleted.ending, LineEnding::Cr);
    assert_eq!(deleted.old_lineno, Some(2));
    let inserted = diff.hunks[0]
        .lines
        .iter()
        .find(|line| line.tag == TextTag::Insert)
        .unwrap();
    assert_eq!(inserted.text, "B");
    assert_eq!(inserted.ending, LineEnding::Cr);
    assert_eq!(inserted.new_lineno, Some(2));

    let mixed = compare_text("one\r\ntwo\rthree\nfour", "one\r\ntwo\rTHREE\nfour", 0, 100);
    assert_eq!(mixed.left_lines, 4);
    assert_eq!(mixed.right_lines, 4);
    assert!(!mixed.left_final_newline);
    assert!(!mixed.right_final_newline);
    let hunk = &mixed.hunks[0];
    assert_eq!(hunk.old_start, 3);
    assert_eq!(hunk.new_start, 3);
    let deleted = hunk
        .lines
        .iter()
        .find(|line| line.tag == TextTag::Delete)
        .unwrap();
    assert_eq!(deleted.text, "three");
    assert_eq!(deleted.ending, LineEnding::Lf);
    assert_eq!(deleted.old_lineno, Some(3));
    let inserted = hunk
        .lines
        .iter()
        .find(|line| line.tag == TextTag::Insert)
        .unwrap();
    assert_eq!(inserted.text, "THREE");
    assert_eq!(inserted.ending, LineEnding::Lf);
    assert_eq!(inserted.new_lineno, Some(3));
}

#[test]
fn reports_line_ending_only_changes() {
    let diff = compare_text("a\r\nb\r\n", "a\nb\n", 2, 100);
    assert_eq!(diff.added_lines, 2);
    assert_eq!(diff.removed_lines, 2);
    let hunk = &diff.hunks[0];
    let deleted: Vec<_> = hunk
        .lines
        .iter()
        .filter(|line| line.tag == TextTag::Delete)
        .collect();
    assert_eq!(deleted.len(), 2);
    assert!(
        deleted
            .iter()
            .all(|line| line.ending == LineEnding::Crlf && !line.text.is_empty())
    );
    let inserted: Vec<_> = hunk
        .lines
        .iter()
        .filter(|line| line.tag == TextTag::Insert)
        .collect();
    assert_eq!(inserted.len(), 2);
    assert!(
        inserted
            .iter()
            .all(|line| line.ending == LineEnding::Lf && !line.text.is_empty())
    );
}

#[test]
fn final_newline_difference_survives_normalization() {
    let diff = compare_text_options("value", "VALUE\n", 3, 100, false, true);
    assert_eq!(diff.added_lines, 1);
    assert_eq!(diff.removed_lines, 1);
    assert!(!diff.left_final_newline);
    assert!(diff.right_final_newline);
    let hunk = &diff.hunks[0];
    assert!(hunk.lines.iter().any(|line| {
        line.tag == TextTag::Delete && line.text == "value" && line.ending == LineEnding::NoNewline
    }));
    assert!(hunk.lines.iter().any(|line| {
        line.tag == TextTag::Insert && line.text == "VALUE" && line.ending == LineEnding::Lf
    }));
}

#[test]
fn normalization_handles_cr_line_endings() {
    let diff = compare_text_options("Keep\r  value\r", "keep\nvalue\n", 3, 100, true, true);
    assert_eq!(diff.left_lines, 2);
    assert_eq!(diff.right_lines, 2);
    assert_eq!(diff.added_lines, 0);
    assert_eq!(diff.removed_lines, 0);
    assert!(diff.hunks.is_empty());

    let diff = compare_text_options("a\rb\rc", "a\rX\rc", 0, 100, false, true);
    assert_eq!(diff.left_lines, 3);
    assert_eq!(diff.right_lines, 3);
    assert_eq!(diff.added_lines, 1);
    assert_eq!(diff.removed_lines, 1);
    assert_eq!(diff.hunks[0].old_start, 2);
    assert_eq!(diff.hunks[0].new_start, 2);
    assert!(
        diff.hunks[0]
            .lines
            .iter()
            .any(|line| line.tag == TextTag::Insert && line.text == "X")
    );
}

#[test]
fn utf8_bom_invalid_bytes_are_marked_lossy() {
    let valid = decode_text(&[0xEF, 0xBB, 0xBF, b'o', b'k']);
    assert_eq!(valid.text, "ok");
    assert_eq!(valid.encoding, "UTF-8 (BOM)");
    assert!(!valid.lossy);

    let invalid = decode_text(&[0xEF, 0xBB, 0xBF, b'o', 0xFF, b'k']);
    assert_eq!(invalid.text, "o\u{FFFD}k");
    assert_eq!(invalid.encoding, "UTF-8 (BOM)");
    assert!(invalid.lossy);
}

#[test]
fn decodes_bomless_utf16le_and_be() {
    let sample = "caf\u{e9}\nworld\n";
    let mut little_endian = Vec::new();
    let mut big_endian = Vec::new();
    for unit in sample.encode_utf16() {
        little_endian.extend_from_slice(&unit.to_le_bytes());
        big_endian.extend_from_slice(&unit.to_be_bytes());
    }

    let decoded = decode_text(&little_endian);
    assert_eq!(decoded.text, sample);
    assert_eq!(decoded.encoding, "UTF-16LE");
    assert!(!decoded.lossy);

    let decoded = decode_text(&big_endian);
    assert_eq!(decoded.text, sample);
    assert_eq!(decoded.encoding, "UTF-16BE");
    assert!(!decoded.lossy);
}

#[test]
fn utf16_bom_keeps_declared_endianness() {
    // FF FE (LE BOM), U+FFFE (FE FF), 'A' (41 00). Re-running BOM sniffing on
    // the remainder of an already stripped file would misread FE FF as a BE
    // BOM and switch byte order.
    let decoded = decode_text(&[0xFF, 0xFE, 0xFE, 0xFF, 0x41, 0x00]);
    assert_eq!(decoded.encoding, "UTF-16LE");
    assert_eq!(decoded.text, "\u{FFFE}A");
    assert!(!decoded.lossy);
}

#[test]
fn utf16_bom_invalid_surrogates_are_marked_lossy() {
    let decoded = decode_text(&[0xFF, 0xFE, 0x41, 0x00, 0x00, 0xD8]);
    assert_eq!(decoded.encoding, "UTF-16LE");
    assert!(decoded.lossy);
    assert!(decoded.text.starts_with('A'));
    assert!(decoded.text.contains('\u{FFFD}'));
}

#[test]
fn decodes_gbk_text_without_bom() {
    let original = "这是用来检测中文编码的文本，包含足够多的汉字以便识别。\r\n第二行内容。\r\n";
    let (bytes, _, had_errors) = encoding_rs::GBK.encode(original);
    assert!(!had_errors);
    let decoded = decode_text(&bytes);
    assert_eq!(decoded.text, original);
    assert_eq!(decoded.encoding, "GBK");
    assert!(!decoded.lossy);
}

#[test]
fn large_modified_text_uses_bounded_patience_diff() {
    for ending in ["\n", "\r\n"] {
        let mut left = String::new();
        let mut right = String::new();
        for index in 0..6_000 {
            let changed = index % 10 == 5;
            left.push_str(&format!(
                "record-{index:05} payload=aaaaaaaaaaaaaaaaaaaaaaaaaaaa old{ending}"
            ));
            right.push_str(&format!(
                "record-{index:05} payload=aaaaaaaaaaaaaaaaaaaaaaaaaaaa {}{ending}",
                if changed { "new" } else { "old" }
            ));
        }
        let diff = compare_text(&left, &right, 3, 1_000);
        assert_eq!(diff.added_lines, 600, "ending {ending:?}");
        assert_eq!(diff.removed_lines, 600, "ending {ending:?}");
        assert_eq!(diff.left_lines, 6_000);
        assert_eq!(diff.right_lines, 6_000);
        assert_eq!(diff.hunks.len(), 600);
        assert!(!diff.truncated);
        assert_eq!(diff.hunks[0].old_start, 3);
        assert_eq!(diff.hunks[0].new_start, 3);
        let first_changed = diff.hunks[0]
            .lines
            .iter()
            .find(|line| line.tag == TextTag::Delete)
            .expect("first deleted line");
        assert_eq!(first_changed.old_lineno, Some(6));
        assert!(first_changed.text.starts_with("record-00005"));
        assert!(first_changed.text.ends_with(" old"));
    }
}

#[test]
fn large_repetitive_text_keeps_repeated_matching_lines() {
    let variants = [
        "variant-0 ".to_string() + &"x".repeat(40) + "\n",
        "variant-1 ".to_string() + &"x".repeat(40) + "\n",
        "variant-2 ".to_string() + &"x".repeat(40) + "\n",
        "variant-3 ".to_string() + &"x".repeat(40) + "\n",
        "variant-4 ".to_string() + &"x".repeat(40) + "\n",
    ];
    let changed = "CHANGED   ".to_string() + &"x".repeat(40) + "\n";
    let mut left = String::new();
    let mut right = String::new();
    for index in 0..6_000 {
        left.push_str(&variants[index % variants.len()]);
        if index <= 5_900 && index % 100 == 0 {
            right.push_str(&changed);
        } else {
            right.push_str(&variants[index % variants.len()]);
        }
    }
    assert!(left.len() > 256 * 1024);
    let diff = compare_text(&left, &right, 0, 1_000);
    assert_eq!(diff.left_lines, 6_000);
    assert_eq!(diff.right_lines, 6_000);
    assert_eq!(diff.added_lines, 60);
    assert_eq!(diff.removed_lines, 60);
    assert_eq!(diff.hunks.len(), 60);
    assert!(!diff.truncated);
    assert_eq!(diff.hunks[0].old_start, 1);
    assert_eq!(diff.hunks[0].new_start, 1);
    let hunk = &diff.hunks[0];
    assert!(
        hunk.lines
            .iter()
            .any(|line| line.tag == TextTag::Delete && line.text.starts_with("variant-0"))
    );
    assert!(
        hunk.lines
            .iter()
            .any(|line| line.tag == TextTag::Insert && line.text.starts_with("CHANGED"))
    );
    let matches = diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.tag == TextTag::Equal)
        .count();
    assert_eq!(matches, 0, "context 0 should not include equal lines");
}

#[test]
fn word_spans_reconstruct_changed_lines() {
    let diff = compare_text("let value = 1;\n", "let value = 22;\n", 3, 100);
    let hunk = &diff.hunks[0];
    for tag in [TextTag::Delete, TextTag::Insert] {
        let line = hunk.lines.iter().find(|line| line.tag == tag).unwrap();
        let reconstructed: String = line.spans.iter().map(|span| span.text.as_str()).collect();
        assert_eq!(reconstructed, line.text);
        assert!(line.spans.iter().any(|span| span.changed));
    }
}

#[test]
fn lossy_decoding_exposes_additive_warning_signal() {
    let (valid, warning) = decode_text_with_warning(b"clean text\n", "left");
    assert!(!valid.lossy);
    assert!(warning.is_none());

    let (lossy, warning) = decode_text_with_warning(&[0xEF, 0xBB, 0xBF, b'o', 0xFF, b'k'], "left");
    assert!(lossy.lossy);
    let warning = warning.expect("lossy decoding warning");
    assert!(warning.contains("left"), "{warning}");
    assert!(warning.contains("UTF-8 (BOM)"), "{warning}");
    assert!(warning.contains("lossy"), "{warning}");
    assert_eq!(
        lossy.lossy_warning("right").as_deref(),
        Some(
            "right: UTF-8 (BOM) decoding was lossy; invalid byte sequences were replaced and comparison may be incomplete"
        )
    );
}

#[test]
fn engine_warns_and_marks_completeness_for_lossy_text_decoding() {
    use crate::engine::{DiffEngine, DiffOptions};
    use crate::model::ComparisonCompleteness;

    let dir = tempfile::tempdir().unwrap();
    let left_path = dir.path().join("left.txt");
    let right_path = dir.path().join("right.txt");
    std::fs::write(&left_path, [0xEF, 0xBB, 0xBF, b'o', 0xFF, b'k', b'\n']).unwrap();
    std::fs::write(&right_path, b"ok\n").unwrap();

    let report = DiffEngine::new(DiffOptions::default())
        .compare(&left_path, &right_path)
        .unwrap();
    assert_eq!(report.status, crate::model::DiffStatus::Different);
    assert_eq!(report.completeness, ComparisonCompleteness::DetailTruncated);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("left") && warning.contains("lossy")),
        "{:?}",
        report.warnings
    );
    match &report.root.body {
        crate::model::DiffBody::Text(diff) => {
            assert_eq!(diff.encoding_left, "UTF-8 (BOM)");
            assert_eq!(diff.encoding_right, "UTF-8");
        }
        other => panic!("expected text diff, got {other:?}"),
    }

    let clean_left = dir.path().join("clean-left.txt");
    let clean_right = dir.path().join("clean-right.txt");
    std::fs::write(&clean_left, b"ok\n").unwrap();
    std::fs::write(&clean_right, b"OK\n").unwrap();
    let clean = DiffEngine::new(DiffOptions::default())
        .compare(&clean_left, &clean_right)
        .unwrap();
    assert_eq!(clean.completeness, ComparisonCompleteness::Complete);
    assert!(
        !clean
            .warnings
            .iter()
            .any(|warning| warning.contains("lossy")),
        "{:?}",
        clean.warnings
    );
}

#[test]
fn engine_decodes_bomless_utf16_unknown_extensions_instead_of_utf8_nul_text() {
    use crate::engine::{DiffEngine, DiffOptions};
    use crate::model::{ComparisonCompleteness, DiffBody, DiffStatus};

    let encode = |text: &str| -> Vec<u8> {
        let mut out = Vec::new();
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    };
    let dir = tempfile::tempdir().unwrap();
    let left_path = dir.path().join("left.unknownext");
    let right_path = dir.path().join("right.unknownext");
    std::fs::write(&left_path, encode("alpha\nbeta\n")).unwrap();
    std::fs::write(&right_path, encode("alpha\nBETA\n")).unwrap();

    let report = DiffEngine::new(DiffOptions::default())
        .compare(&left_path, &right_path)
        .unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert_eq!(report.completeness, ComparisonCompleteness::Complete);
    assert_eq!(report.left.kind, crate::model::FileKind::Text);
    match &report.root.body {
        DiffBody::Text(diff) => {
            assert_eq!(diff.encoding_left, "UTF-16LE");
            assert_eq!(diff.encoding_right, "UTF-16LE");
            assert_eq!(diff.added_lines, 1);
            assert_eq!(diff.removed_lines, 1);
            let lines: Vec<_> = diff
                .hunks
                .iter()
                .flat_map(|hunk| &hunk.lines)
                .map(|line| line.text.as_str())
                .collect();
            assert!(lines.contains(&"beta"), "{lines:?}");
            assert!(lines.contains(&"BETA"), "{lines:?}");
        }
        other => panic!("expected text diff, got {other:?}"),
    }
}
