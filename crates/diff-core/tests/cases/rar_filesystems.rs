use diff_core::model::{DiffBody, DiffStatus, FileKind};
use diff_core::{DiffEngine, DiffOptions};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn rar4_crc(bytes: &[u8]) -> u16 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum() as u16
}

fn rar4_header(header_type: u8, flags: u16, body: &[u8]) -> Vec<u8> {
    let size = u16::try_from(7 + body.len()).unwrap();
    let mut header = vec![0u8; 7];
    header[2] = header_type;
    header[3..5].copy_from_slice(&flags.to_le_bytes());
    header[5..7].copy_from_slice(&size.to_le_bytes());
    header.extend_from_slice(body);
    let crc = rar4_crc(&header[2..]);
    header[0..2].copy_from_slice(&crc.to_le_bytes());
    header
}

fn build_rar(name: &str, data: &[u8], unpacked_size: u32) -> Vec<u8> {
    let mut archive = Vec::new();
    archive.extend_from_slice(b"Rar!\x1a\x07\x00");
    archive.extend_from_slice(&rar4_header(0x73, 0, &[0u8; 6]));
    let mut body = vec![0u8; 25];
    body[0..4].copy_from_slice(&(data.len() as u32).to_le_bytes());
    body[4..8].copy_from_slice(&unpacked_size.to_le_bytes());
    body[8] = 3;
    body[9..13].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    body[17] = 29;
    body[18] = 0x30;
    body[19..21].copy_from_slice(&(name.len() as u16).to_le_bytes());
    body[21..25].copy_from_slice(&0x20u32.to_le_bytes());
    body.extend_from_slice(name.as_bytes());
    archive.extend_from_slice(&rar4_header(0x74, 0, &body));
    archive.extend_from_slice(data);
    archive.extend_from_slice(&rar4_header(0x7b, 0, &[]));
    archive
}

fn build_fat12(label: &[u8; 11]) -> Vec<u8> {
    let mut image = vec![0u8; 16 * 512];
    image[0] = 0xeb;
    image[1] = 0x3c;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"MSDOS5.0");
    image[11..13].copy_from_slice(&512u16.to_le_bytes());
    image[13] = 1;
    image[14..16].copy_from_slice(&1u16.to_le_bytes());
    image[16] = 1;
    image[17..19].copy_from_slice(&16u16.to_le_bytes());
    image[19..21].copy_from_slice(&16u16.to_le_bytes());
    image[21] = 0xf8;
    image[22..24].copy_from_slice(&1u16.to_le_bytes());
    image[24..26].copy_from_slice(&18u16.to_le_bytes());
    image[26..28].copy_from_slice(&2u16.to_le_bytes());
    image[36] = 0x80;
    image[38] = 0x29;
    image[39..43].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    image[43..54].copy_from_slice(label);
    image[54..62].copy_from_slice(b"FAT12   ");
    image[510] = 0x55;
    image[511] = 0xaa;
    let fat = 512usize;
    // FAT12 clusters 2 and 3 are end-of-chain.
    let set = |bytes: &mut [u8], cluster: usize, value: u16| {
        let offset = cluster + cluster / 2;
        if cluster.is_multiple_of(2) {
            bytes[offset] = value as u8;
            bytes[offset + 1] = (bytes[offset + 1] & 0xf0) | ((value >> 8) as u8 & 0x0f);
        } else {
            bytes[offset] = (bytes[offset] & 0x0f) | ((value << 4) as u8 & 0xf0);
            bytes[offset + 1] = (value >> 4) as u8;
        }
    };
    let table = &mut image[fat..fat + 512];
    set(table, 0, 0xff8);
    set(table, 1, 0xfff);
    set(table, 2, 0xfff);
    set(table, 3, 0xfff);
    let root = 1024usize;
    let mut entry = [0u8; 32];
    entry[0..11].copy_from_slice(b"HELLO   TXT");
    entry[11] = 0x20;
    entry[26..28].copy_from_slice(&2u16.to_le_bytes());
    entry[28..32].copy_from_slice(&5u32.to_le_bytes());
    image[root..root + 32].copy_from_slice(&entry);
    image
}

fn build_ntfs(serial: u64) -> Vec<u8> {
    let mut image = vec![0u8; 512];
    image[0] = 0xeb;
    image[1] = 0x52;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"NTFS    ");
    image[11..13].copy_from_slice(&512u16.to_le_bytes());
    image[13] = 1;
    image[21] = 0xf8;
    image[24..26].copy_from_slice(&63u16.to_le_bytes());
    image[26..28].copy_from_slice(&255u16.to_le_bytes());
    image[40..48].copy_from_slice(&100u64.to_le_bytes());
    image[48..56].copy_from_slice(&4u64.to_le_bytes());
    image[56..64].copy_from_slice(&8u64.to_le_bytes());
    image[64] = 0xf6;
    image[68] = 1;
    image[72..80].copy_from_slice(&serial.to_le_bytes());
    image[510] = 0x55;
    image[511] = 0xaa;
    image
}

fn build_hfs_plus(free_blocks: u32) -> Vec<u8> {
    let mut image = vec![0u8; 16 * 512];
    let header = 1024usize;
    let put_u16 = |bytes: &mut [u8], offset: usize, value: u16| {
        bytes[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
    };
    let put_u32 = |bytes: &mut [u8], offset: usize, value: u32| {
        bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    };
    let put_u64 = |bytes: &mut [u8], offset: usize, value: u64| {
        bytes[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
    };
    put_u16(&mut image, header, 0x482b);
    put_u16(&mut image, header + 2, 4);
    put_u32(&mut image, header + 4, 0x2000);
    image[header + 8..header + 12].copy_from_slice(b"HFSJ");
    put_u32(&mut image, header + 16, 2_082_845_800);
    put_u32(&mut image, header + 20, 2_082_846_800);
    put_u32(&mut image, header + 32, 2);
    put_u32(&mut image, header + 36, 3);
    put_u32(&mut image, header + 40, 512);
    put_u32(&mut image, header + 44, 16);
    put_u32(&mut image, header + 48, free_blocks);
    put_u64(&mut image, header + 112, 8192);
    put_u32(&mut image, header + 124, 16);
    put_u32(&mut image, header + 128, 0);
    put_u32(&mut image, header + 132, 16);
    image
}

fn write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
}

#[test]
fn engine_dispatches_rar_and_filesystem_metadata_diffs() {
    let dir = tempdir().unwrap();
    let cases = vec![
        (
            "old.rar",
            "new.rar",
            FileKind::Rar,
            "rar",
            build_rar("a.txt", b"one", 3),
            build_rar("b.txt", b"two", 4),
        ),
        (
            "old.fat",
            "new.fat",
            FileKind::Fat,
            "fat",
            build_fat12(b"OLDVOL     "),
            build_fat12(b"NEWVOL     "),
        ),
        (
            "old.ntfs",
            "new.ntfs",
            FileKind::Ntfs,
            "ntfs",
            build_ntfs(0x1111),
            build_ntfs(0x2222),
        ),
        (
            "old.hfs",
            "new.hfs",
            FileKind::Hfs,
            "hfs",
            build_hfs_plus(6),
            build_hfs_plus(5),
        ),
    ];
    for (old_name, new_name, kind, format, old_bytes, new_bytes) in cases {
        let old_path = dir.path().join(old_name);
        let new_path = dir.path().join(new_name);
        write(&old_path, &old_bytes);
        write(&new_path, &new_bytes);
        let report = engine().compare(&old_path, &new_path).unwrap();
        assert_eq!(report.status, DiffStatus::Different, "{format}");
        assert_eq!(report.left.kind, kind, "{format}");
        assert_eq!(report.right.kind, kind, "{format}");
        assert!(
            report.warnings.is_empty(),
            "{format}: {:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, format, "{format}");
                assert!(!diff.changes.is_empty(), "{format}");
            }
            other => panic!("expected structured diff for {format}, got {other:?}"),
        }
        let equal = engine().compare(&old_path, &old_path).unwrap();
        assert_eq!(equal.status, DiffStatus::Equal, "{format} self compare");
        assert_eq!(equal.left.kind, kind, "{format} equal kind");
    }
}

#[test]
fn malformed_rar_and_filesystem_images_fall_back_to_binary() {
    let dir = tempdir().unwrap();
    for (old_name, new_name, expected_kind) in [
        ("old.rar", "new.rar", FileKind::Rar),
        ("old.fat", "new.fat", FileKind::Fat),
        ("old.ntfs", "new.ntfs", FileKind::Ntfs),
        ("old.hfs", "new.hfs", FileKind::Hfs),
    ] {
        let old_path = dir.path().join(old_name);
        let new_path = dir.path().join(new_name);
        write(&old_path, &[0u8, 1, 2, 3, 4, 5]);
        write(&new_path, &[0u8, 1, 2, 3, 4, 6]);
        let report = engine().compare(&old_path, &new_path).unwrap();
        assert_eq!(report.status, DiffStatus::Different, "{old_name}");
        assert_eq!(report.left.kind, expected_kind, "{old_name}");
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("falling back to binary diff")),
            "{old_name}: {:?}",
            report.warnings
        );
        assert!(
            matches!(report.root.body, DiffBody::Binary(_)),
            "{old_name}: {:?}",
            report.root.body
        );
    }
}

#[test]
fn rar_and_filesystem_formats_work_in_lazy_mode() {
    let mut options = DiffOptions::default();
    options.lazy = true;
    options.jobs = 1;
    let lazy = DiffEngine::new(options);
    let dir = tempdir().unwrap();
    for (old_name, new_name, format, old_bytes, new_bytes) in [
        (
            "old.rar",
            "new.rar",
            "rar",
            build_rar("a.txt", b"one", 3),
            build_rar("b.txt", b"two", 4),
        ),
        (
            "old.fat",
            "new.fat",
            "fat",
            build_fat12(b"OLDVOL     "),
            build_fat12(b"NEWVOL     "),
        ),
        (
            "old.ntfs",
            "new.ntfs",
            "ntfs",
            build_ntfs(0x1111),
            build_ntfs(0x2222),
        ),
        (
            "old.hfs",
            "new.hfs",
            "hfs",
            build_hfs_plus(6),
            build_hfs_plus(5),
        ),
    ] {
        let old_path = dir.path().join(old_name);
        let new_path = dir.path().join(new_name);
        write(&old_path, &old_bytes);
        write(&new_path, &new_bytes);
        let report = lazy.compare(&old_path, &new_path).unwrap();
        assert_eq!(report.status, DiffStatus::Different, "{format}");
        assert!(
            report.warnings.is_empty(),
            "{format}: {:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => assert_eq!(diff.format, format),
            other => panic!("expected structured lazy diff for {format}, got {other:?}"),
        }
        let equal = lazy.compare(&old_path, &old_path).unwrap();
        assert_eq!(equal.status, DiffStatus::Equal, "{format} lazy equal");
    }
}

#[test]
fn filesystem_images_are_detected_by_magic_with_img_extension() {
    let dir = tempdir().unwrap();
    let cases = [
        ("fat.img", build_fat12(b"IMG        "), FileKind::Fat, "fat"),
        ("ntfs.img", build_ntfs(0x3333), FileKind::Ntfs, "ntfs"),
        ("hfs.img", build_hfs_plus(6), FileKind::Hfs, "hfs"),
    ];
    for (name, bytes, kind, format) in cases {
        let left = dir.path().join(name);
        let right = dir.path().join(format!("changed-{name}"));
        let mut changed = bytes.clone();
        // Flip a byte in a metadata area that every format parses (not the magic).
        if format == "fat" {
            changed[39] ^= 0xff;
        } else if format == "ntfs" {
            changed[72] ^= 0xff;
        } else {
            changed[1024 + 16] ^= 0x01;
        }
        write(&left, &bytes);
        write(&right, &changed);
        let report = engine().compare(&left, &right).unwrap();
        assert_eq!(report.left.kind, kind, "{format}");
        assert_eq!(report.status, DiffStatus::Different, "{format}");
        match &report.root.body {
            DiffBody::Structured(diff) => assert_eq!(diff.format, format),
            other => panic!("expected {format} structured diff, got {other:?}"),
        }
    }
}
