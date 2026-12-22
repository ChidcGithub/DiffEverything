use diff_core::model::{DiffBody, DiffStatus};
use diff_core::{DiffEngine, DiffOptions};
use std::path::PathBuf;

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn write_pair(
    dir: &std::path::Path,
    left_name: &str,
    left: &[u8],
    right_name: &str,
    right: &[u8],
) -> (PathBuf, PathBuf) {
    let left_path = dir.join(left_name);
    let right_path = dir.join(right_name);
    std::fs::write(&left_path, left).unwrap();
    std::fs::write(&right_path, right).unwrap();
    (left_path, right_path)
}

fn put_varint32(output: &mut Vec<u8>, mut value: u32) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        output.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn put_varint64(output: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        output.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn encode_handle(offset: u64, size: u64) -> Vec<u8> {
    let mut output = Vec::new();
    put_varint64(&mut output, offset);
    put_varint64(&mut output, size);
    output
}

fn internal_key(user_key: &str) -> Vec<u8> {
    let mut key = user_key.as_bytes().to_vec();
    let tag = (1u64 << 8) | 1u64;
    key.extend_from_slice(&tag.to_le_bytes());
    key
}

fn build_block(entries: &[(Vec<u8>, Vec<u8>)], restart_interval: usize) -> Vec<u8> {
    let mut buffer = Vec::new();
    let mut restarts = vec![0u32];
    let mut counter = 0usize;
    let mut last_key: Vec<u8> = Vec::new();
    for (key, value) in entries {
        let shared = if counter >= restart_interval {
            restarts.push(buffer.len() as u32);
            counter = 0;
            0usize
        } else {
            last_key
                .iter()
                .zip(key.iter())
                .take_while(|(left, right)| left == right)
                .count()
        };
        let non_shared = key.len() - shared;
        put_varint32(&mut buffer, shared as u32);
        put_varint32(&mut buffer, non_shared as u32);
        put_varint32(&mut buffer, value.len() as u32);
        buffer.extend_from_slice(&key[shared..]);
        buffer.extend_from_slice(value);
        last_key = key.clone();
        counter += 1;
    }
    for restart in &restarts {
        buffer.extend_from_slice(&restart.to_le_bytes());
    }
    buffer.extend_from_slice(&(restarts.len() as u32).to_le_bytes());
    buffer
}

fn write_block(file: &mut Vec<u8>, payload: &[u8], compression_id: u8) -> (u64, u64) {
    let stored = if compression_id == 1 {
        snap::raw::Encoder::new()
            .compress_vec(payload)
            .expect("snappy compress")
    } else {
        payload.to_vec()
    };
    let offset = file.len() as u64;
    let size = stored.len() as u64;
    file.extend_from_slice(&stored);
    file.push(compression_id);
    file.extend_from_slice(&0u32.to_le_bytes());
    (offset, size)
}

const BLOCK_BASED_MAGIC: u64 = 0x88e2_41b7_85f4_cff7;

fn build_sst(entries: &[(&str, &str)], compression_id: u8, entries_per_block: usize) -> Vec<u8> {
    let mut file = Vec::new();
    let mut data_handles: Vec<(u64, u64)> = Vec::new();
    let mut index_keys: Vec<Vec<u8>> = Vec::new();
    for chunk in entries.chunks(entries_per_block.max(1)) {
        let block_entries: Vec<(Vec<u8>, Vec<u8>)> = chunk
            .iter()
            .map(|(key, value)| (internal_key(key), value.as_bytes().to_vec()))
            .collect();
        let payload = build_block(&block_entries, 2);
        data_handles.push(write_block(&mut file, &payload, compression_id));
        index_keys.push(block_entries.last().expect("chunk entry").0.clone());
    }

    let mut index_entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for (index, (offset, size)) in data_handles.iter().enumerate() {
        index_entries.push((index_keys[index].clone(), encode_handle(*offset, *size)));
    }
    let index_payload = build_block(&index_entries, 2);
    let index_handle = write_block(&mut file, &index_payload, 0);

    // The index handle sits in the footer for format_version <= 5; an empty
    // metaindex block is still written to match RocksDB's layout.
    let meta_entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let meta_payload = build_block(&meta_entries, 1);
    let meta_handle = write_block(&mut file, &meta_payload, 0);

    let mut footer = vec![0u8; 53];
    footer[0] = 0; // no checksum
    let meta_bytes = encode_handle(meta_handle.0, meta_handle.1);
    let index_bytes = encode_handle(index_handle.0, index_handle.1);
    footer[1..1 + meta_bytes.len()].copy_from_slice(&meta_bytes);
    footer[1 + meta_bytes.len()..1 + meta_bytes.len() + index_bytes.len()]
        .copy_from_slice(&index_bytes);
    footer[41..45].copy_from_slice(&5u32.to_le_bytes());
    footer[45..53].copy_from_slice(&BLOCK_BASED_MAGIC.to_le_bytes());
    file.extend_from_slice(&footer);
    file
}

fn build_sst_without_properties(
    entries: &[(&str, &str)],
    compression_id: u8,
    entries_per_block: usize,
) -> Vec<u8> {
    // Same layout helper, minus any properties block (the helper above still
    // writes an empty metaindex and places the index handle in the footer).
    build_sst(entries, compression_id, entries_per_block)
}

#[test]
fn compares_rocksdb_sstables_semantically_with_fallback_and_lazy_mode() {
    let dir = tempfile::tempdir().unwrap();
    let old = build_sst(
        &[("alpha", "one"), ("beta", "two"), ("gamma", "three")],
        1,
        2,
    );
    let new = build_sst(
        &[("alpha", "one"), ("beta", "changed"), ("gamma", "three")],
        0,
        3,
    );
    let (left, right) = write_pair(dir.path(), "old.sst", &old, "new.ldb", &new);
    let report = engine().compare(&left, &right).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "rocksdb-sstable");
            assert!(!diff.changes.is_empty());
        }
        other => panic!("expected structured diff, got {other:?}"),
    }

    let equal = engine().compare(&left, &left).unwrap();
    assert_eq!(equal.status, DiffStatus::Equal);
    assert!(matches!(equal.root.body, DiffBody::Equal(_)));

    let mut lazy_options = DiffOptions::default();
    lazy_options.lazy = true;
    lazy_options.jobs = 1;
    let lazy = DiffEngine::new(lazy_options)
        .compare(&left, &right)
        .unwrap();
    assert_eq!(lazy.status, DiffStatus::Different);
    assert!(lazy.warnings.is_empty(), "{:?}", lazy.warnings);
    assert!(matches!(lazy.root.body, DiffBody::Structured(_)));

    // Same logical entries, different block split and compression: layout
    // metadata (block counts, compression histogram, physical handles) is
    // excluded from semantic comparison.
    let entries = [("alpha", "one"), ("beta", "two"), ("gamma", "three")];
    let compact = build_sst_without_properties(&entries, 0, 3);
    let split = build_sst_without_properties(&entries, 1, 1);
    let (layout_left, layout_right) =
        write_pair(dir.path(), "compact.sst", &compact, "split.ldb", &split);
    let layout_report = engine().compare(&layout_left, &layout_right).unwrap();
    assert_eq!(
        layout_report.status,
        DiffStatus::Equal,
        "warnings={:?}",
        layout_report.warnings
    );
    assert!(
        layout_report.warnings.is_empty(),
        "{:?}",
        layout_report.warnings
    );

    // Malformed SSTables fall back to binary comparison with a warning.
    let malformed_left = dir.path().join("bad-old.sst");
    let malformed_right = dir.path().join("bad-new.sst");
    std::fs::write(&malformed_left, b"not a rocksdb sstable").unwrap();
    std::fs::write(&malformed_right, b"not a rocksdb sstable either").unwrap();
    let fallback = engine().compare(&malformed_left, &malformed_right).unwrap();
    assert_eq!(fallback.status, DiffStatus::Different);
    assert!(
        fallback
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary")),
        "{:?}",
        fallback.warnings
    );
    assert!(
        matches!(fallback.root.body, DiffBody::Binary(_)),
        "{:?}",
        fallback.root.body
    );

    // A structurally truncated valid file also falls back to binary diff.
    let truncated = old[..old.len() - 12].to_vec();
    let (truncated_left, truncated_right) = write_pair(
        dir.path(),
        "trunc-old.sst",
        &truncated,
        "trunc-new.sst",
        &old,
    );
    let truncated_report = engine().compare(&truncated_left, &truncated_right).unwrap();
    assert_eq!(truncated_report.status, DiffStatus::Different);
    assert!(
        truncated_report
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary")),
        "{:?}",
        truncated_report.warnings
    );
    assert!(matches!(truncated_report.root.body, DiffBody::Binary(_)));
}
