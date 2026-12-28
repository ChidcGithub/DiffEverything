//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn zlib_lzma2_bzip2_hdiff_encoders_roundtrip() {
    let large = vec![b'B'; 50_000];
    for (name, patch) in [
        ("zlib", create_pure_hdiff_zlib(&[], &large)),
        ("lzma2", create_pure_hdiff_lzma2(&[], &large)),
        ("bzip2", create_pure_hdiff_bzip2(&[], &large)),
    ] {
        assert!(
            patch.starts_with(format!("HDIFF13&{name}\0").as_bytes()),
            "{name}"
        );
        assert!(patch.len() < 10_000, "{name}: {}", patch.len());
        assert_eq!(apply_pure_hdiff(&[], &patch).unwrap(), large, "{name}");
    }
}

#[test]
fn zlib_lzma2_bzip2_dir_hdiff_roundtrip() {
    let workspace = tempfile::tempdir().unwrap();
    let old = workspace.path().join("old");
    let new = workspace.path().join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(old.join("keep.txt"), b"old").unwrap();
    std::fs::write(new.join("keep.txt"), b"new").unwrap();
    std::fs::write(new.join("large.txt"), vec![b'C'; 50_000]).unwrap();

    for (name, create) in [
        (
            "zlib",
            create_pure_dir_hdiff_zlib as fn(&Path, &Path) -> Result<Vec<u8>>,
        ),
        (
            "lzma2",
            create_pure_dir_hdiff_lzma2 as fn(&Path, &Path) -> Result<Vec<u8>>,
        ),
        (
            "bzip2",
            create_pure_dir_hdiff_bzip2 as fn(&Path, &Path) -> Result<Vec<u8>>,
        ),
    ] {
        let out = workspace.path().join(format!("out-{name}"));
        let patch = create(&old, &new).unwrap();
        assert!(
            patch.starts_with(format!("HDIFF19&{name}&fadler64\0").as_bytes()),
            "{name}"
        );
        apply_pure_dir_hdiff(&old, &patch, &out).unwrap();
        assert_eq!(std::fs::read(out.join("keep.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(out.join("large.txt")).unwrap().len(), 50_000);
    }
}

#[test]
fn zstd_hdiff_encoder_roundtrip() {
    let old = b"the quick brown fox jumps over the lazy dog\nwith a second line\n";
    let new =
        b"the quick red fox jumps over a very lazy dog\nwith a changed second line\nand a tail\n";
    let patch = create_pure_hdiff_zstd(old, new);
    assert!(patch.starts_with(b"HDIFF13&zstd\0"));
    assert_eq!(apply_pure_hdiff(old, &patch).unwrap(), new);

    let large_new = vec![b'A'; 50_000];
    let large_patch = create_pure_hdiff_zstd(&[], &large_new);
    assert!(large_patch.len() < 10_000, "{}", large_patch.len());
    assert_eq!(apply_pure_hdiff(&[], &large_patch).unwrap(), large_new);
}

#[test]
fn zstd_dir_hdiff_roundtrip() {
    let workspace = tempfile::tempdir().unwrap();
    let old = workspace.path().join("old");
    let new = workspace.path().join("new");
    let out = workspace.path().join("out");
    std::fs::create_dir_all(old.join("nested")).unwrap();
    std::fs::create_dir_all(new.join("sub")).unwrap();
    std::fs::write(old.join("keep.txt"), b"old").unwrap();
    std::fs::write(old.join("same.txt"), b"same").unwrap();
    std::fs::write(old.join("remove.txt"), b"remove").unwrap();
    std::fs::write(old.join("nested/old.txt"), b"old nested").unwrap();
    std::fs::write(new.join("keep.txt"), b"new").unwrap();
    std::fs::write(new.join("same.txt"), b"same").unwrap();
    std::fs::write(new.join("added.txt"), b"added").unwrap();
    std::fs::write(new.join("sub/deep.txt"), b"deep").unwrap();
    std::fs::write(new.join("large.txt"), vec![b'x'; 50_000]).unwrap();

    let plain = create_pure_dir_hdiff(&old, &new).unwrap();
    let patch = create_pure_dir_hdiff_zstd(&old, &new).unwrap();
    assert!(patch.starts_with(b"HDIFF19&zstd&fadler64\0"));
    assert!(
        patch.len() < plain.len(),
        "{} !< {}",
        patch.len(),
        plain.len()
    );
    apply_pure_dir_hdiff(&old, &patch, &out).unwrap();
    assert_eq!(std::fs::read(out.join("keep.txt")).unwrap(), b"new");
    assert_eq!(std::fs::read(out.join("same.txt")).unwrap(), b"same");
    assert_eq!(std::fs::read(out.join("sub/deep.txt")).unwrap(), b"deep");
    assert!(!out.join("remove.txt").exists());
}

#[test]
fn fadler64_matches_official_directory_checksums() {
    assert_eq!(fadler64(b""), 1);
    assert_eq!(fadler64(b"old"), 0xe668_d4dc_b4ae_66a5);
    assert_eq!(fadler64(b"newadded"), 0xb9be_39c5_b556_1a97);
    assert_eq!(fadler64(b"same"), 0xc1e5_0323_ae2a_402c);
}

#[test]
fn pure_dir_hdiff_roundtrip() {
    let workspace = tempfile::tempdir().unwrap();
    let old = workspace.path().join("old");
    let new = workspace.path().join("new");
    let out = workspace.path().join("out");
    std::fs::create_dir_all(old.join("nested")).unwrap();
    std::fs::create_dir_all(new.join("sub")).unwrap();
    std::fs::write(old.join("keep.txt"), b"old").unwrap();
    std::fs::write(old.join("same.txt"), b"same").unwrap();
    std::fs::write(old.join("remove.txt"), b"remove").unwrap();
    std::fs::write(old.join("nested/old.txt"), b"old nested").unwrap();
    std::fs::write(new.join("keep.txt"), b"new").unwrap();
    std::fs::write(new.join("same.txt"), b"same").unwrap();
    std::fs::write(new.join("added.txt"), b"added").unwrap();
    std::fs::write(new.join("empty.txt"), b"").unwrap();
    std::fs::write(new.join("sub/deep.txt"), b"deep").unwrap();

    let patch = create_pure_dir_hdiff(&old, &new).unwrap();
    assert!(patch.starts_with(b"HDIFF19&&fadler64\0"));
    apply_pure_dir_hdiff(&old, &patch, &out).unwrap();

    assert_eq!(std::fs::read(out.join("keep.txt")).unwrap(), b"new");
    assert_eq!(std::fs::read(out.join("same.txt")).unwrap(), b"same");
    assert_eq!(std::fs::read(out.join("added.txt")).unwrap(), b"added");
    assert_eq!(std::fs::read(out.join("empty.txt")).unwrap(), b"");
    assert_eq!(std::fs::read(out.join("sub/deep.txt")).unwrap(), b"deep");
    assert!(!out.join("remove.txt").exists());
    assert!(!out.join("nested/old.txt").exists());
}

#[test]
fn uncompressed_hdiff_roundtrip() {
    let workspace = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let old = std::fs::read(workspace.join("fixtures/binary/old.bin")).unwrap();
    let expected = std::fs::read(workspace.join("fixtures/binary/new.bin")).unwrap();
    let patch = std::fs::read(workspace.join("fixtures/hdiff/change.hdiff")).unwrap();
    assert!(is_uncompressed_hdiff(&patch));
    let actual = apply_pure_hdiff(&old, &patch).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn compressed_zstd_hdiff_roundtrip() {
    let workspace = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let old = std::fs::read(workspace.join("fixtures/hdiff/large-old.bin")).unwrap();
    let expected = std::fs::read(workspace.join("fixtures/hdiff/large-new.bin")).unwrap();
    let patch = std::fs::read(workspace.join("fixtures/hdiff/large-zstd.hdiff")).unwrap();
    assert!(is_pure_hdiff(&patch));
    assert!(!is_uncompressed_hdiff(&patch));
    let actual = apply_pure_hdiff(&old, &patch).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn compressed_lzma2_hdiff_roundtrip() {
    let workspace = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let old = std::fs::read(workspace.join("fixtures/hdiff/large-old.bin")).unwrap();
    let expected = std::fs::read(workspace.join("fixtures/hdiff/large-new.bin")).unwrap();
    let patch = std::fs::read(workspace.join("fixtures/hdiff/large-lzma2.hdiff")).unwrap();
    assert!(is_pure_hdiff(&patch));
    assert!(!is_uncompressed_hdiff(&patch));
    let actual = apply_pure_hdiff(&old, &patch).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn pure_hdiff_encoder_roundtrip() {
    let old = b"the quick brown fox jumps over the lazy dog\nwith a second line\n";
    let new = b"the quick red fox jumps over a very lazy dog\nwith a changed second line\nand an extra tail\n";
    let patch = create_pure_hdiff(old, new);
    assert!(is_uncompressed_hdiff(&patch));
    assert_eq!(apply_pure_hdiff(old, &patch).unwrap(), new);

    let empty = create_pure_hdiff(b"", b"new file\n");
    assert_eq!(apply_pure_hdiff(b"", &empty).unwrap(), b"new file\n");
    let removed = create_pure_hdiff(b"removed file\n", b"");
    assert_eq!(apply_pure_hdiff(b"removed file\n", &removed).unwrap(), b"");
}

#[test]
fn patch_roundtrip() {
    let old = b"the quick brown fox jumps over the lazy dog";
    let new = b"the quick red fox jumps over the very lazy dog";
    let patch = create_patch(old, new).unwrap();
    let restored = apply_patch(old, &patch).unwrap();
    assert_eq!(restored, new);

    let empty = create_patch(b"old", b"").unwrap();
    assert_eq!(apply_patch(b"old", &empty).unwrap(), b"");
}

fn bsdiff_record(mix_len: u64, copy_len: u64, seek: i64) -> Vec<u8> {
    let mut record = Vec::new();
    record.extend_from_slice(&mix_len.to_le_bytes());
    record.extend_from_slice(&copy_len.to_le_bytes());
    if seek < 0 {
        let raw = seek.unsigned_abs() | (1u64 << 63);
        record.extend_from_slice(&raw.to_le_bytes());
    } else {
        record.extend_from_slice(&(seek as u64).to_le_bytes());
    }
    record
}

#[test]
fn bsdiff_rejects_malformed_records_and_bounds_output() {
    assert_eq!(apply_patch(b"old", b"").unwrap(), b"");
    assert!(apply_patch(b"old", &[0u8; 23]).is_err());
    assert!(apply_patch(b"old", &bsdiff_record(5, 0, 0)).is_err());
    let mut too_long_old = bsdiff_record(4, 0, 0);
    too_long_old.extend_from_slice(&[0u8; 4]);
    assert!(apply_patch(b"old", &too_long_old).is_err());
    assert!(apply_patch(b"old", &bsdiff_record(0, 0, -1)).is_err());
    let mut huge_record = bsdiff_record(u64::MAX, 1, 0);
    huge_record.extend_from_slice(&[0u8; 4]);
    assert!(apply_patch(b"old", &huge_record).is_err());
}

#[test]
fn hdiff_rejects_varint_overflow_and_trailing_bytes() {
    let overflow = [
        0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00,
    ];
    let mut position = 0;
    assert!(read_hdiff_varint(&overflow, &mut position).is_err());

    let mut encoded = Vec::new();
    write_hdiff_varint(&mut encoded, usize::MAX);
    let mut position = 0;
    assert_eq!(
        read_hdiff_varint(&encoded, &mut position).unwrap(),
        usize::MAX
    );

    let mut patch = create_pure_hdiff(b"old", b"new");
    patch.push(0);
    assert!(!is_pure_hdiff(&patch));
    assert!(apply_pure_hdiff(b"old", &patch).is_err());
}

#[test]
fn hdiff_rejects_oversized_declarations() {
    let mut oversized_new = b"HDIFF13&\0".to_vec();
    write_hdiff_varint(&mut oversized_new, MAX_HDIFF_SIZE + 1);
    write_hdiff_varint(&mut oversized_new, 0);
    write_hdiff_varint(&mut oversized_new, 0);
    for _ in 0..8 {
        write_hdiff_varint(&mut oversized_new, 0);
    }
    assert!(apply_pure_hdiff(&[], &oversized_new).is_err());

    let mut too_many_covers = b"HDIFF13&\0".to_vec();
    write_hdiff_varint(&mut too_many_covers, 0);
    write_hdiff_varint(&mut too_many_covers, 0);
    write_hdiff_varint(&mut too_many_covers, 5);
    for _ in 0..8 {
        write_hdiff_varint(&mut too_many_covers, 0);
    }
    assert!(apply_pure_hdiff(&[], &too_many_covers).is_err());
}

#[test]
fn directory_checksum_mismatches_and_corruption_are_rejected() {
    let workspace = tempfile::tempdir().unwrap();
    let old = workspace.path().join("old");
    let new = workspace.path().join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(old.join("keep.txt"), b"old").unwrap();
    std::fs::write(new.join("keep.txt"), b"new").unwrap();
    std::fs::write(old.join("same.txt"), b"same").unwrap();
    std::fs::write(new.join("same.txt"), b"same").unwrap();
    let patch = create_pure_dir_hdiff(&old, &new).unwrap();
    let checksum_start = dir_patch_checksum_start(&patch);

    for offset in [0usize, 8, 16, 24] {
        let mut corrupted = patch.clone();
        corrupted[checksum_start + offset] ^= 0x01;
        let out = workspace.path().join(format!("out-checksum-{offset}"));
        let error = apply_pure_dir_hdiff(&old, &corrupted, &out).unwrap_err();
        assert!(
            error.to_string().contains("checksum mismatch"),
            "{offset}: {error}"
        );
        assert!(!out.exists(), "{offset}");
    }

    let mut corrupted_payload = patch.clone();
    let last = corrupted_payload.len() - 1;
    corrupted_payload[last] ^= 0x01;
    let out = workspace.path().join("out-payload");
    let error = apply_pure_dir_hdiff(&old, &corrupted_payload, &out).unwrap_err();
    assert!(error.to_string().contains("checksum mismatch"), "{error}");
    assert!(!out.exists());
}

#[test]
fn directory_patch_rejects_unsafe_or_conflicting_paths_without_output() {
    let workspace = tempfile::tempdir().unwrap();
    let old = workspace.path().join("old");
    std::fs::create_dir_all(&old).unwrap();

    let unsafe_patch = build_test_dir_patch(&["../evil"], &[1], &[3], b"abc");
    let out = workspace.path().join("out-unsafe");
    let error = apply_pure_dir_hdiff(&old, &unsafe_patch, &out).unwrap_err();
    assert!(
        error.to_string().contains("unsafe directory patch path"),
        "{error}"
    );
    assert!(!out.exists());

    let duplicate_patch = build_test_dir_patch(&["dup.txt", "dup.txt"], &[1], &[3], b"abc");
    let out = workspace.path().join("out-duplicate");
    let error = apply_pure_dir_hdiff(&old, &duplicate_patch, &out).unwrap_err();
    assert!(
        error.to_string().contains("duplicate directory patch path"),
        "{error}"
    );
    assert!(!out.exists());

    let conflict_patch = build_test_dir_patch(&["a", "a/b"], &[1], &[2], b"ab");
    let out = workspace.path().join("out-conflict");
    let error = apply_pure_dir_hdiff(&old, &conflict_patch, &out).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("conflicting directory patch path"),
        "{error}"
    );
    assert!(!out.exists());
}

fn build_same_file_patch(new_path: &str, old_path: &str, size: usize) -> Vec<u8> {
    let old_path_sum_size = 1 + old_path.len() + 1;
    let new_path_sum_size = 1 + new_path.len() + 1;
    let mut head = vec![0u8];
    head.extend_from_slice(old_path.as_bytes());
    head.push(0);
    head.push(0);
    head.extend_from_slice(new_path.as_bytes());
    head.push(0);
    pack_hdiff_same_pairs(&mut head, &[(1, 1)]);
    let hdiff = create_pure_hdiff(&[], b"");
    let mut patch = b"HDIFF19&&\0".to_vec();
    write_hdiff_varint(&mut patch, 1);
    write_hdiff_varint(&mut patch, 1);
    write_hdiff_varint(&mut patch, 2);
    write_hdiff_varint(&mut patch, old_path_sum_size);
    write_hdiff_varint(&mut patch, 2);
    write_hdiff_varint(&mut patch, new_path_sum_size);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 1);
    write_hdiff_varint(&mut patch, size);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, head.len());
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    patch.extend_from_slice(&head);
    patch.extend_from_slice(&hdiff);
    patch
}

#[test]
fn directory_patch_rejects_output_overlap_and_symlink_sources() {
    let workspace = tempfile::tempdir().unwrap();
    let old = workspace.path().join("old");
    let new = workspace.path().join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(old.join("keep.txt"), b"old").unwrap();
    std::fs::write(new.join("keep.txt"), b"new").unwrap();
    let patch = create_pure_dir_hdiff(&old, &new).unwrap();

    let nested = old.join("nested-out");
    let error = apply_pure_dir_hdiff(&old, &patch, &nested).unwrap_err();
    assert!(error.to_string().contains("overlap"), "{error}");
    assert!(!nested.exists());
    let error = apply_pure_dir_hdiff(&old, &patch, &old).unwrap_err();
    assert!(error.to_string().contains("overlap"), "{error}");
    assert_eq!(std::fs::read(old.join("keep.txt")).unwrap(), b"old");

    let outside = workspace.path().join("outside-secret.txt");
    std::fs::write(&outside, b"outside secret").unwrap();
    let link = old.join("link.txt");
    let linked = {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, &link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(&outside, &link).is_ok()
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    };
    if !linked {
        return;
    }
    let symlink_patch = build_same_file_patch("stolen.txt", "link.txt", 14);
    let out = workspace.path().join("out-symlink");
    let error = apply_pure_dir_hdiff(&old, &symlink_patch, &out).unwrap_err();
    assert!(error.to_string().contains("symbolic link"), "{error}");
    assert!(!out.exists());
}

#[test]
fn directory_patch_rejects_huge_path_counts_and_index_overflow() {
    let mut position = 0;
    assert!(read_c_strings(&[0u8], &mut position, usize::MAX, 1).is_err());

    let mut increments = Vec::new();
    write_hdiff_varint(&mut increments, 1);
    write_hdiff_varint(&mut increments, usize::MAX);
    let mut position = 0;
    assert!(read_inc_list(&increments, &mut position, 2, 10).is_err());
}

fn dir_patch_checksum_start(patch: &[u8]) -> usize {
    let mut position = b"HDIFF19".len();
    assert_eq!(patch.get(position), Some(&b'&'));
    position += 1;
    let compress_end = patch[position..]
        .iter()
        .position(|byte| *byte == b'&')
        .unwrap()
        + position;
    position = compress_end + 1;
    let checksum_end = patch[position..]
        .iter()
        .position(|byte| *byte == 0)
        .unwrap()
        + position;
    position = checksum_end + 1;
    for _ in 0..19 {
        read_hdiff_varint(patch, &mut position).unwrap();
    }
    position
}

fn build_test_dir_patch(
    new_paths: &[&str],
    new_ref_list: &[usize],
    new_ref_sizes: &[usize],
    new_stream: &[u8],
) -> Vec<u8> {
    let new_path_sum_size = 1 + new_paths.iter().map(|path| path.len() + 1).sum::<usize>();
    let mut head = vec![0u8, 0u8]; // old root and new root
    for path in new_paths {
        head.extend_from_slice(path.as_bytes());
        head.push(0);
    }
    pack_hdiff_inc_list(&mut head, new_ref_list.iter().copied());
    for size in new_ref_sizes {
        write_hdiff_varint(&mut head, *size);
    }
    let hdiff = create_pure_hdiff(&[], new_stream);
    let mut patch = b"HDIFF19&&fadler64\0".to_vec();
    write_hdiff_varint(&mut patch, 1);
    write_hdiff_varint(&mut patch, 1);
    write_hdiff_varint(&mut patch, 1); // old root
    write_hdiff_varint(&mut patch, 1);
    write_hdiff_varint(&mut patch, new_paths.len() + 1);
    write_hdiff_varint(&mut patch, new_path_sum_size);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, new_ref_list.len());
    write_hdiff_varint(&mut patch, new_stream.len());
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, head.len());
    write_hdiff_varint(&mut patch, 0);
    write_hdiff_varint(&mut patch, 8);
    write_fadler64(&mut patch, &[]);
    write_fadler64(&mut patch, new_stream);
    write_fadler64(&mut patch, &[]);
    let checksum_offset = patch.len();
    patch.extend_from_slice(&[0u8; 8]);
    patch.extend_from_slice(&head);
    patch.extend_from_slice(&hdiff);
    let mut checksum_hasher = Fadler64::new();
    checksum_hasher.update(&patch[..checksum_offset]);
    checksum_hasher.update(&patch[checksum_offset + 8..]);
    let checksum = checksum_hasher.finish();
    patch[checksum_offset..checksum_offset + 8].copy_from_slice(&checksum.to_le_bytes());
    patch
}
