//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn counts_differing_bytes_and_first_offset() {
    let diff = compare_binary(&[0, 1, 2, 3], &[0, 1, 9, 3], 10);
    assert_eq!(diff.differing_bytes, 1);
    assert_eq!(diff.first_difference, Some(2));
    assert_eq!(diff.rows.len(), 1);
}

#[test]
fn handles_length_change() {
    let diff = compare_binary(&[0, 1], &[0, 1, 2, 3], 10);
    assert_eq!(diff.differing_bytes, 2);
    assert_eq!(diff.first_difference, Some(2));
    assert!(diff.rows.is_empty());
    let tail = diff.tail.expect("tail summary");
    assert_eq!(tail.side, crate::model::PresenceSide::RightOnly);
    assert_eq!(tail.start, 2);
    assert_eq!(tail.length, 2);
    assert_eq!(tail.repeated_byte, None);
}

#[test]
fn summarizes_large_uniform_tail_without_hex_rows() {
    let left = vec![0xff; 4 * 1024 * 1024];
    let right = left[..1024].to_vec();
    let diff = compare_binary(&left, &right, 10);
    assert_eq!(diff.differing_bytes, (left.len() - right.len()) as u64);
    assert!(diff.rows.is_empty());
    assert_eq!(diff.first_difference, Some(1024));
    let tail = diff.tail.expect("tail summary");
    assert_eq!(tail.side, crate::model::PresenceSide::LeftOnly);
    assert_eq!(tail.repeated_byte, Some(0xff));
    assert!(tail.description().contains("left has"));
    assert!(tail.description().contains("0xff"));
}

#[test]
fn identical_input_is_empty() {
    let diff = compare_binary(b"same", b"same", 10);
    assert_eq!(diff.differing_bytes, 0);
    assert!(diff.rows.is_empty());
}

#[test]
fn formats_rows_and_missing_bytes() {
    let full = compare_binary(b"AB\x00\x7f\xff", b"AC\x00\x7f\xfe", 10);
    assert_eq!(full.differing_bytes, 2);
    assert_eq!(full.first_difference, Some(1));
    assert_eq!(full.rows.len(), 1);
    let row = &full.rows[0];
    assert_eq!(row.offset, 0);
    assert_eq!(row.left_hex, "41 42 00 7f ff");
    assert_eq!(row.right_hex, "41 43 00 7f fe");
    assert_eq!(row.left_ascii, "AB...");
    assert_eq!(row.right_ascii, "AC...");

    let partial = compare_binary(b"a", b"bcd", 10);
    assert_eq!(partial.differing_bytes, 3);
    assert_eq!(partial.first_difference, Some(0));
    assert!(partial.tail.is_none());
    let row = &partial.rows[0];
    assert_eq!(row.left_hex, "61 -- --");
    assert_eq!(row.right_hex, "62 63 64");
    assert_eq!(row.left_ascii, "a  ");
    assert_eq!(row.right_ascii, "bcd");
}

#[test]
fn truncated_rows_still_count_every_differing_byte() {
    let left = vec![0u8; 16 * 5];
    let right = vec![1u8; 16 * 5];
    let diff = compare_binary(&left, &right, 2);
    assert_eq!(diff.differing_bytes, (16 * 5) as u64);
    assert_eq!(diff.first_difference, Some(0));
    assert_eq!(diff.rows.len(), 2);
    assert_eq!(diff.rows[0].offset, 0);
    assert_eq!(diff.rows[1].offset, 16);
    assert!(diff.truncated);

    let exact = compare_binary(&left, &right, 5);
    assert_eq!(exact.rows.len(), 5);
    assert!(!exact.truncated);

    let none = compare_binary(&left, &right, 0);
    assert!(none.rows.is_empty());
    assert!(none.truncated);
    assert_eq!(none.differing_bytes, (16 * 5) as u64);

    // Equal rows after the last reported difference do not mark truncation.
    let mut sparse_right = left.clone();
    sparse_right[0] = 2;
    sparse_right[16] = 2;
    let sparse = compare_binary(&left, &sparse_right, 2);
    assert_eq!(sparse.rows.len(), 2);
    assert!(!sparse.truncated);
    assert_eq!(sparse.differing_bytes, 2);
}

#[test]
fn reports_only_differing_rows_at_large_offsets() {
    let mut left = vec![0u8; 0x10020];
    let mut right = left.clone();
    left[0x10013] = 1;
    right[0x10013] = 2;
    let diff = compare_binary(&left, &right, 10);
    assert_eq!(diff.differing_bytes, 1);
    assert_eq!(diff.first_difference, Some(0x10013));
    assert_eq!(diff.rows.len(), 1);
    let row = &diff.rows[0];
    assert_eq!(row.offset, 0x10010);
    assert_eq!(row.left_ascii, ".".repeat(16));
    assert_eq!(row.right_ascii, ".".repeat(16));
    assert_eq!(row.left_hex.split(' ').nth(3), Some("01"));
    assert_eq!(row.right_hex.split(' ').nth(3), Some("02"));
}

#[test]
fn file_streaming_matches_in_memory_binary_diff() {
    let dir = tempfile::tempdir().unwrap();
    let mut large_left = vec![0u8; 4096];
    for (index, byte) in large_left.iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    let mut large_right = large_left.clone();
    large_right[17] ^= 0x55;
    large_right[2049] ^= 0x01;
    large_right[4095] ^= 0x80;
    let cases = [
        (vec![], vec![]),
        (b"same".to_vec(), b"same".to_vec()),
        (b"a".to_vec(), b"bcd".to_vec()),
        (vec![0u8; 16 * 5], vec![1u8; 16 * 5]),
        (large_left.clone(), large_right),
        ([vec![7u8; 1020], vec![9u8; 100]].concat(), vec![7u8; 1020]),
        (vec![7u8; 1020], [vec![7u8; 1020], vec![9u8; 100]].concat()),
        (
            [vec![7u8; 1020], vec![8u8; 80]].concat(),
            [vec![7u8; 1020], vec![9u8; 80]].concat(),
        ),
    ];
    for (case_index, (left, right)) in cases.iter().enumerate() {
        let left_path = dir.path().join(format!("left-{case_index}.bin"));
        let right_path = dir.path().join(format!("right-{case_index}.bin"));
        std::fs::write(&left_path, left).unwrap();
        std::fs::write(&right_path, right).unwrap();
        for max_rows in [0usize, 1, 3, 200] {
            let expected = compare_binary(left, right, max_rows);
            let streamed = compare_binary_files(
                &left_path,
                &right_path,
                left.len() as u64,
                right.len() as u64,
                max_rows,
            )
            .unwrap()
            .expect("unchanged files");
            assert_eq!(
                serde_json::to_value(&streamed).unwrap(),
                serde_json::to_value(&expected).unwrap(),
                "case {case_index}, max_rows {max_rows}"
            );
        }
    }
}

#[test]
fn file_streaming_falls_back_when_metadata_is_stale() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.bin");
    let right = dir.path().join("right.bin");
    std::fs::write(&left, b"abcdef").unwrap();
    std::fs::write(&right, b"abcxyz").unwrap();
    assert!(
        compare_binary_files(&left, &right, 5, 6, 10)
            .unwrap()
            .is_none()
    );
}

#[test]
fn handles_empty_sides_and_one_sided_tails() {
    let diff = compare_binary(&[], &[1, 2, 3], 0);
    assert_eq!(diff.left_len, 0);
    assert_eq!(diff.right_len, 3);
    assert_eq!(diff.differing_bytes, 3);
    assert_eq!(diff.first_difference, Some(0));
    assert!(diff.rows.is_empty());
    assert!(!diff.truncated);
    let tail = diff.tail.expect("tail summary");
    assert_eq!(tail.side, crate::model::PresenceSide::RightOnly);
    assert_eq!(tail.start, 0);
    assert_eq!(tail.length, 3);
    assert_eq!(tail.repeated_byte, None);

    let empty = compare_binary(&[], &[], 0);
    assert_eq!(empty.left_len, 0);
    assert_eq!(empty.right_len, 0);
    assert_eq!(empty.differing_bytes, 0);
    assert_eq!(empty.first_difference, None);
    assert!(empty.rows.is_empty());
    assert!(empty.tail.is_none());
    assert!(!empty.truncated);

    let left_longer = compare_binary(&[1, 2, 3, 4], &[1, 2], 10);
    let tail = left_longer.tail.expect("left tail");
    assert_eq!(tail.side, crate::model::PresenceSide::LeftOnly);
    assert_eq!(tail.start, 2);
    assert_eq!(tail.length, 2);
    assert_eq!(tail.repeated_byte, None);
}
