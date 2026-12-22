use diff_core::model::{DiffBody, DiffStatus, FileKind};
use diff_core::{DiffEngine, DiffOptions};
use sha2::{Digest, Sha256};
use std::path::Path;

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn put_u16_le(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32_le(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64_le(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

// ---------------------------------------------------------------------------
// Minimal synthetic builders
// ---------------------------------------------------------------------------

fn exfat_set_checksum(set: &[u8]) -> u16 {
    let mut checksum = 0u16;
    for (entry_index, entry) in set.as_chunks::<32>().0.iter().enumerate() {
        for (byte_index, &byte) in entry.iter().enumerate() {
            if entry_index == 0 && (byte_index == 2 || byte_index == 3) {
                continue;
            }
            checksum = checksum.rotate_right(1).wrapping_add(u16::from(byte));
        }
    }
    checksum
}

fn build_exfat(file_name: &str, serial: u32) -> Vec<u8> {
    let volume_length = 57usize;
    let mut image = vec![0u8; volume_length * 512];
    image[0] = 0xeb;
    image[1] = 0x76;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"EXFAT   ");
    put_u64_le(&mut image, 72, volume_length as u64);
    put_u32_le(&mut image, 80, 24);
    put_u32_le(&mut image, 84, 1);
    put_u32_le(&mut image, 88, 25);
    put_u32_le(&mut image, 92, 16);
    put_u32_le(&mut image, 96, 2);
    put_u32_le(&mut image, 100, serial);
    put_u16_le(&mut image, 104, 0x0100);
    image[108] = 9;
    image[109] = 1;
    image[110] = 1;
    image[111] = 0x80;
    image[112] = 0xff;
    put_u16_le(&mut image, 510, 0xaa55);
    let fat = 24 * 512;
    put_u32_le(&mut image, fat, 0xffff_fff8);
    put_u32_le(&mut image, fat + 4, 0xffff_ffff);
    put_u32_le(&mut image, fat + 8, 0xffff_ffff);

    let units: Vec<u16> = file_name.encode_utf16().collect();
    let name_entries = units.len().div_ceil(15).max(1);
    let secondary = 1 + name_entries;
    let mut set = vec![0u8; (secondary + 1) * 32];
    set[0] = 0x85;
    set[1] = secondary as u8;
    put_u16_le(&mut set, 4, 0x20);
    put_u32_le(&mut set, 8, 0x5b5a_6d4a);
    set[32] = 0xc0;
    set[33] = 0x03;
    set[35] = units.len() as u8;
    put_u32_le(&mut set, 32 + 20, 3);
    put_u64_le(&mut set, 32 + 24, 4096);
    for (index, chunk) in units.chunks(15).enumerate() {
        let entry = &mut set[64 + index * 32..64 + index * 32 + 32];
        entry[0] = 0xc1;
        for (unit_index, unit) in chunk.iter().enumerate() {
            put_u16_le(entry, 2 + unit_index * 2, *unit);
        }
    }
    let checksum = exfat_set_checksum(&set);
    put_u16_le(&mut set, 2, checksum);
    let root = 25 * 512;
    image[root..root + set.len()].copy_from_slice(&set);
    image
}

fn write_dstring(field: &mut [u8], text: &str) {
    field.fill(0);
    if field.len() < 2 {
        return;
    }
    field[0] = 8;
    let bytes = text.as_bytes();
    let length = bytes.len().min(field.len() - 2);
    field[1] = length as u8;
    field[2..2 + length].copy_from_slice(&bytes[..length]);
}

fn write_regid(field: &mut [u8], identifier: &str, suffix: &[u8; 8]) {
    field.fill(0);
    let bytes = identifier.as_bytes();
    let length = bytes.len().min(23);
    field[1..1 + length].copy_from_slice(&bytes[..length]);
    field[24..32].copy_from_slice(suffix);
}

fn write_charspec(field: &mut [u8]) {
    field.fill(0);
    let info = b"OSTA Compressed Unicode";
    let length = info.len().min(field.len().saturating_sub(1));
    field[1..1 + length].copy_from_slice(&info[..length]);
}

fn seal_udf_tag(block: &mut [u8], identifier: u16, location: u32) {
    put_u16_le(block, 0, identifier);
    put_u16_le(block, 2, 2);
    block[4] = 0;
    block[5] = 0;
    put_u16_le(block, 6, 1);
    put_u16_le(block, 8, 0);
    put_u16_le(block, 10, 0);
    put_u32_le(block, 12, location);
    let mut checksum = 0u8;
    for (index, &byte) in block.iter().take(16).enumerate() {
        if index != 4 {
            checksum = checksum.wrapping_add(byte);
        }
    }
    block[4] = checksum;
}

fn build_udf(volume_identifier: &str, logical_volume_identifier: &str) -> Vec<u8> {
    const VDS_START: usize = 257;
    const SECTOR: usize = 2048;
    let mut image = vec![0u8; 260 * SECTOR];
    for (sector, ident) in [
        (16usize, b"BEA01"),
        (17usize, b"NSR03"),
        (18usize, b"TEA01"),
    ] {
        let base = sector * SECTOR;
        image[base + 1..base + 6].copy_from_slice(ident);
        image[base + 6] = 1;
    }
    {
        let base = 256 * SECTOR;
        let block = &mut image[base..base + SECTOR];
        put_u32_le(block, 16, (3 * SECTOR) as u32);
        put_u32_le(block, 20, VDS_START as u32);
        seal_udf_tag(block, 2, 256);
    }
    {
        let base = VDS_START * SECTOR;
        let block = &mut image[base..base + SECTOR];
        put_u32_le(block, 16, 1);
        write_dstring(&mut block[24..56], volume_identifier);
        put_u16_le(block, 56, 1);
        put_u16_le(block, 58, 1);
        put_u16_le(block, 60, 2);
        put_u16_le(block, 62, 2);
        write_dstring(&mut block[72..200], "INTEGRATIONSET");
        write_charspec(&mut block[200..264]);
        write_charspec(&mut block[264..328]);
        write_regid(&mut block[344..376], "APP", &[0u8; 8]);
        write_regid(&mut block[388..420], "IMPL", &[0u8; 8]);
        seal_udf_tag(block, 1, VDS_START as u32);
    }
    {
        let base = (VDS_START + 1) * SECTOR;
        let block = &mut image[base..base + SECTOR];
        put_u32_le(block, 16, 2);
        write_charspec(&mut block[20..84]);
        write_dstring(&mut block[84..212], logical_volume_identifier);
        put_u32_le(block, 212, 2048);
        let mut suffix = [0u8; 8];
        put_u16_le(&mut suffix, 0, 0x0201);
        write_regid(&mut block[216..248], "*OSTA UDF Compliant", &suffix);
        put_u32_le(block, 248, 2048);
        put_u32_le(block, 252, 0);
        put_u16_le(block, 256, 0);
        put_u32_le(block, 264, 6);
        put_u32_le(block, 268, 1);
        write_regid(&mut block[272..304], "IMPLVD", &[0u8; 8]);
        block[440..446].copy_from_slice(&[1, 6, 1, 0, 0, 0]);
        seal_udf_tag(block, 6, (VDS_START + 1) as u32);
    }
    {
        let base = (VDS_START + 2) * SECTOR;
        let block = &mut image[base..base + SECTOR];
        seal_udf_tag(block, 8, (VDS_START + 2) as u32);
    }
    image
}

fn build_android_lp(partition_name: &str, num_sectors: u64) -> Vec<u8> {
    const GEOMETRY: usize = 4096;
    const BACKUP_GEOMETRY: usize = 8192;
    const METADATA: usize = 12288;
    const METADATA_SIZE: usize = 4096;
    let mut image = vec![0u8; METADATA + METADATA_SIZE];
    let mut geometry = [0u8; 52];
    put_u32_le(&mut geometry, 0, 0x616c_4467);
    put_u32_le(&mut geometry, 4, 52);
    put_u32_le(&mut geometry, 40, METADATA_SIZE as u32);
    put_u32_le(&mut geometry, 44, 1);
    put_u32_le(&mut geometry, 48, 4096);
    let digest = Sha256::digest(geometry);
    geometry[8..40].copy_from_slice(&digest);
    image[GEOMETRY..GEOMETRY + 52].copy_from_slice(&geometry);
    image[BACKUP_GEOMETRY..BACKUP_GEOMETRY + 52].copy_from_slice(&geometry);

    let mut tables = Vec::new();
    let mut partition = [0u8; 52];
    let name = partition_name.as_bytes();
    let name_len = name.len().min(36);
    partition[..name_len].copy_from_slice(&name[..name_len]);
    put_u32_le(&mut partition, 44, 1);
    tables.extend_from_slice(&partition);
    let mut extent = [0u8; 24];
    put_u64_le(&mut extent, 0, num_sectors);
    put_u32_le(&mut extent, 8, 0);
    put_u64_le(&mut extent, 12, 0x1000);
    put_u32_le(&mut extent, 20, 0);
    tables.extend_from_slice(&extent);
    let mut group = [0u8; 48];
    group[..7].copy_from_slice(b"default");
    tables.extend_from_slice(&group);
    let mut device = [0u8; 64];
    put_u64_le(&mut device, 0, 20_480);
    put_u64_le(&mut device, 16, 8 * 1024 * 1024);
    device[24..29].copy_from_slice(b"super");
    tables.extend_from_slice(&device);

    let header_size = 128usize;
    let mut header = vec![0u8; header_size];
    put_u32_le(&mut header, 0, 0x414c_5030);
    put_u16_le(&mut header, 4, 10);
    put_u16_le(&mut header, 6, 1);
    put_u32_le(&mut header, 8, header_size as u32);
    put_u32_le(&mut header, 44, tables.len() as u32);
    for (offset, table_offset, entries, entry_size) in [
        (80usize, 0u32, 1u32, 52u32),
        (92, 52, 1, 24),
        (104, 76, 1, 48),
        (116, 124, 1, 64),
    ] {
        put_u32_le(&mut header, offset, table_offset);
        put_u32_le(&mut header, offset + 4, entries);
        put_u32_le(&mut header, offset + 8, entry_size);
    }
    let tables_checksum = Sha256::digest(&tables);
    header[48..80].copy_from_slice(&tables_checksum);
    let mut header_for_hash = header.clone();
    header_for_hash[12..44].fill(0);
    let header_checksum = Sha256::digest(&header_for_hash);
    header[12..44].copy_from_slice(&header_checksum);
    let mut blob = vec![0u8; METADATA_SIZE];
    blob[..header.len()].copy_from_slice(&header);
    blob[header.len()..header.len() + tables.len()].copy_from_slice(&tables);
    image[METADATA..METADATA + blob.len()].copy_from_slice(&blob);
    image
}

fn write_pair(
    dir: &Path,
    old: (&str, &[u8]),
    new: (&str, &[u8]),
) -> (std::path::PathBuf, std::path::PathBuf) {
    let left = dir.join(old.0);
    let right = dir.join(new.0);
    std::fs::write(&left, old.1).unwrap();
    std::fs::write(&right, new.1).unwrap();
    (left, right)
}

struct Case {
    old_name: &'static str,
    new_name: &'static str,
    old: Vec<u8>,
    new: Vec<u8>,
    kind: FileKind,
    format: &'static str,
    expected_path: &'static str,
}

fn format_cases() -> Vec<Case> {
    vec![
        Case {
            old_name: "old-udf.img",
            new_name: "new-udf.img",
            old: build_udf("OLDVOL", "OLD-LV"),
            new: build_udf("NEWVOL", "NEW-LV"),
            kind: FileKind::Udf,
            format: "udf",
            expected_path: "$.volume_identifier",
        },
        Case {
            old_name: "old-exfat.img",
            new_name: "new-exfat.img",
            old: build_exfat("OLD.TXT", 0x1111_1111),
            new: build_exfat("NEW.TXT", 0x2222_2222),
            kind: FileKind::Exfat,
            format: "exfat",
            expected_path: "$.root_directory.entries[0].name",
        },
        Case {
            old_name: "old-super.img",
            new_name: "new-super.img",
            old: build_android_lp("system_a", 1024),
            new: build_android_lp("vendor_a", 2048),
            kind: FileKind::AndroidLp,
            format: "android-lp",
            expected_path: "$.metadata.slots[0].partitions[0].name",
        },
    ]
}

#[test]
fn compares_udf_exfat_android_lp_semantically_and_handles_equality() {
    let dir = tempfile::tempdir().unwrap();
    for case in format_cases() {
        let (left, right) = write_pair(
            dir.path(),
            (case.old_name, &case.old),
            (case.new_name, &case.new),
        );
        let report = engine().compare(&left, &right).unwrap();
        assert_eq!(
            report.status,
            DiffStatus::Different,
            "{}: warnings={:?}",
            case.format,
            report.warnings
        );
        assert_eq!(report.left.kind, case.kind, "{}", case.format);
        assert_eq!(report.right.kind, case.kind, "{}", case.format);
        assert!(
            report.warnings.is_empty(),
            "{}: {:?}",
            case.format,
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, case.format);
                assert!(
                    diff.changes
                        .iter()
                        .any(|change| change.path == case.expected_path),
                    "{}: missing {} in {:?}",
                    case.format,
                    case.expected_path,
                    diff.changes
                        .iter()
                        .map(|change| &change.path)
                        .collect::<Vec<_>>()
                );
            }
            other => panic!(
                "expected structured diff for {}, got {other:?}",
                case.format
            ),
        }
        let equal = engine().compare(&left, &left).unwrap();
        assert_eq!(
            equal.status,
            DiffStatus::Equal,
            "{} self compare",
            case.format
        );
    }
}

#[test]
fn malformed_udf_exfat_android_lp_fall_back_to_binary() {
    let dir = tempfile::tempdir().unwrap();
    for (name, kind) in [
        ("broken-left.udf", FileKind::Udf),
        ("broken-left.exfat", FileKind::Exfat),
        ("broken-left.super.img", FileKind::AndroidLp),
    ] {
        let other_name = name.replace("left", "right");
        let (left, right) = write_pair(
            dir.path(),
            (name, b"not a valid filesystem or partition image"),
            (&other_name, b"another invalid filesystem image"),
        );
        let report = engine().compare(&left, &right).unwrap();
        assert_eq!(report.status, DiffStatus::Different, "{name}");
        assert_eq!(report.left.kind, kind, "{name}");
        assert!(
            matches!(report.root.body, DiffBody::Binary(_)),
            "{name}: expected binary fallback, got {:?}",
            report.root.body
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("falling back to binary")),
            "{name}: warnings={:?}",
            report.warnings
        );
    }
}

#[test]
fn udf_exfat_android_lp_work_in_lazy_mode() {
    let mut options = DiffOptions::default();
    options.lazy = true;
    options.jobs = 1;
    let lazy = DiffEngine::new(options);
    let dir = tempfile::tempdir().unwrap();
    for case in format_cases() {
        let (left, right) = write_pair(
            dir.path(),
            (case.old_name, &case.old),
            (case.new_name, &case.new),
        );
        let report = lazy.compare(&left, &right).unwrap();
        assert_eq!(report.status, DiffStatus::Different, "{}", case.format);
        assert!(
            report.warnings.is_empty(),
            "{}: {:?}",
            case.format,
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => assert_eq!(diff.format, case.format),
            other => panic!(
                "expected structured lazy diff for {}, got {other:?}",
                case.format
            ),
        }
        let equal = lazy.compare(&left, &left).unwrap();
        assert_eq!(
            equal.status,
            DiffStatus::Equal,
            "{} lazy equal",
            case.format
        );
    }
}
