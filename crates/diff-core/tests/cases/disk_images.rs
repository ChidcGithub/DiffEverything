use diff_core::model::{DiffBody, DiffStatus};
use diff_core::{DiffEngine, DiffOptions};
use std::path::PathBuf;

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn put_u16_le(buf: &mut [u8], offset: usize, value: u16) {
    buf[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32_le(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64_le(buf: &mut [u8], offset: usize, value: u64) {
    buf[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn put_u16_be(buf: &mut [u8], offset: usize, value: u16) {
    buf[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
}

fn put_u32_be(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn put_u64_be(buf: &mut [u8], offset: usize, value: u64) {
    buf[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
}

fn put_wim_reshdr(
    buf: &mut [u8],
    offset: usize,
    size_in_wim: u64,
    flags: u8,
    offset_in_wim: u64,
    uncompressed_size: u64,
) {
    let size_and_flags = (size_in_wim & 0x00ff_ffff_ffff_ffff) | (u64::from(flags) << 56);
    put_u64_le(buf, offset, size_and_flags);
    put_u64_le(buf, offset + 8, offset_in_wim);
    put_u64_le(buf, offset + 16, uncompressed_size);
}

fn build_wim(image_name: &str, directory_count: u32) -> Vec<u8> {
    let xml = format!(
        "<WIM><IMAGE INDEX=\"1\"><DIRCOUNT>{directory_count}</DIRCOUNT><FILECOUNT>1</FILECOUNT><NAME>{image_name}</NAME></IMAGE></WIM>"
    );
    let xml_bytes: Vec<u8> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let table_offset = 208usize;
    let xml_offset = table_offset + 50;
    let resource_offset = xml_offset + xml_bytes.len();
    let mut bytes = vec![0u8; resource_offset + 16];
    bytes[0..8].copy_from_slice(b"MSWIM\0\0\0");
    put_u32_le(&mut bytes, 8, 208);
    put_u32_le(&mut bytes, 12, 0x010d00);
    put_u32_le(&mut bytes, 16, 0x0004_0002);
    put_u32_le(&mut bytes, 20, 32_768);
    put_u16_le(&mut bytes, 40, 1);
    put_u16_le(&mut bytes, 42, 1);
    put_u32_le(&mut bytes, 44, 1);
    put_wim_reshdr(&mut bytes, 48, 50, 0, table_offset as u64, 50);
    put_wim_reshdr(
        &mut bytes,
        72,
        xml_bytes.len() as u64,
        0,
        xml_offset as u64,
        xml_bytes.len() as u64,
    );
    put_u32_le(&mut bytes, 120, 1);
    put_wim_reshdr(&mut bytes, table_offset, 8, 0x04, resource_offset as u64, 8);
    put_u16_le(&mut bytes, table_offset + 24, 1);
    put_u32_le(&mut bytes, table_offset + 26, 1);
    bytes[table_offset + 30..table_offset + 50].fill(0xAB);
    bytes[xml_offset..xml_offset + xml_bytes.len()].copy_from_slice(&xml_bytes);
    bytes
}

fn vhd_checksum(footer: &[u8]) -> u32 {
    let mut sum = 0u32;
    for (index, &byte) in footer.iter().enumerate() {
        if !(64..68).contains(&index) {
            sum = sum.wrapping_add(u32::from(byte));
        }
    }
    !sum
}

fn build_fixed_vhd(size: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; size as usize];
    bytes.extend_from_slice(&[0u8; 512]);
    let footer_start = bytes.len() - 512;
    let footer = &mut bytes[footer_start..];
    footer[0..8].copy_from_slice(b"conectix");
    put_u32_be(footer, 8, 2);
    put_u32_be(footer, 12, 0x0001_0000);
    put_u64_be(footer, 16, u64::MAX);
    put_u32_be(footer, 24, 42);
    footer[28..32].copy_from_slice(b"qemu");
    put_u32_be(footer, 32, 0x0005_0003);
    footer[36..40].copy_from_slice(b"Wi2k");
    put_u64_be(footer, 40, size);
    put_u64_be(footer, 48, size);
    put_u16_be(footer, 56, 1);
    footer[58] = 16;
    footer[59] = 63;
    put_u32_be(footer, 60, 2);
    footer[68..84].fill(0x44);
    let checksum = vhd_checksum(footer);
    put_u32_be(footer, 64, checksum);
    bytes
}

fn seal_vhdx(buffer: &mut [u8]) {
    let mut crc = 0xffff_ffffu32;
    for (index, &byte) in buffer.iter().enumerate() {
        let byte = if (4..8).contains(&index) { 0 } else { byte };
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0x82f6_3b78 & mask);
        }
    }
    put_u32_le(buffer, 4, !crc);
}

const VHDX_BAT_GUID: [u8; 16] = [
    0x66, 0x77, 0xc2, 0x2d, 0x23, 0xf6, 0x00, 0x42, 0x9d, 0x64, 0x11, 0x5e, 0x9b, 0xfd, 0x4a, 0x08,
];
const VHDX_METADATA_GUID: [u8; 16] = [
    0x06, 0xa2, 0x7c, 0x8b, 0x90, 0x47, 0x9a, 0x4b, 0xb8, 0xfe, 0x57, 0x5f, 0x05, 0x0f, 0x88, 0x6e,
];

fn build_vhdx(virtual_size: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x30_0000];
    bytes[0..8].copy_from_slice(b"vhdxfile");
    let creator: Vec<u8> = "Integration VHDX"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    bytes[8..8 + creator.len()].copy_from_slice(&creator);
    for (offset, sequence, fill) in [(0x1_0000usize, 1u64, 0x11u8), (0x2_0000usize, 2u64, 0x22u8)] {
        let header = &mut bytes[offset..offset + 4096];
        header[0..4].copy_from_slice(b"head");
        put_u64_le(header, 8, sequence);
        header[16..64].fill(fill);
        put_u16_le(header, 66, 1);
        put_u32_le(header, 68, 0x10_0000);
        put_u64_le(header, 72, 0x40_0000);
        seal_vhdx(header);
    }
    for offset in [0x3_0000usize, 0x4_0000usize] {
        let table = &mut bytes[offset..offset + 65536];
        table[0..4].copy_from_slice(b"regi");
        put_u32_le(table, 8, 2);
        table[16..32].copy_from_slice(&VHDX_BAT_GUID);
        put_u64_le(table, 32, 0x20_0000);
        put_u32_le(table, 40, 0x10_0000);
        put_u32_le(table, 44, 1);
        table[48..64].copy_from_slice(&VHDX_METADATA_GUID);
        put_u64_le(table, 64, 0x10_0000);
        put_u32_le(table, 72, 0x10_0000);
        put_u32_le(table, 76, 1);
        seal_vhdx(table);
    }
    let metadata = &mut bytes[0x10_0000..0x20_0000];
    metadata[0..8].copy_from_slice(b"metadata");
    put_u16_le(metadata, 10, 2);
    let items: [([u8; 16], u32, u32, Vec<u8>); 2] = [
        (
            [
                0x37, 0x67, 0xa1, 0xca, 0x36, 0xfa, 0x43, 0x4d, 0xb3, 0xb6, 0x33, 0xf0, 0xaa, 0x44,
                0xe7, 0x6b,
            ],
            0x200,
            8,
            vec![0x00, 0x00, 0x20, 0x00, 0x00, 0, 0, 0],
        ),
        (
            [
                0x24, 0x42, 0xa5, 0x2f, 0x1b, 0xcd, 0x76, 0x48, 0xb2, 0x11, 0x5d, 0xbe, 0xd8, 0x3b,
                0xf4, 0xb8,
            ],
            0x220,
            8,
            virtual_size.to_le_bytes().to_vec(),
        ),
    ];
    for (index, (guid, offset, length, data)) in items.iter().enumerate() {
        let entry = 32 + index * 32;
        metadata[entry..entry + 16].copy_from_slice(guid);
        put_u32_le(metadata, entry + 16, *offset);
        put_u32_le(metadata, entry + 20, *length);
        put_u32_le(metadata, entry + 24, 1);
        let start = *offset as usize;
        metadata[start..start + data.len()].copy_from_slice(data);
    }
    bytes
}

fn build_vmdk(cid: u32, capacity: u64) -> Vec<u8> {
    let descriptor = format!(
        "# Disk DescriptorFile\nversion=1\nCID={cid:08x}\nparentCID=ffffffff\ncreateType=\"monolithicSparse\"\nRW {capacity} SPARSE \"disk.vmdk\"\nddb.geometry.cylinders = \"1\"\nddb.geometry.heads = \"16\"\nddb.geometry.sectors = \"63\"\n"
    );
    let mut bytes = vec![0u8; 3072];
    bytes[0..4].copy_from_slice(b"KDMV");
    put_u32_le(&mut bytes, 4, 1);
    put_u64_le(&mut bytes, 12, capacity);
    put_u64_le(&mut bytes, 20, 1);
    put_u64_le(&mut bytes, 28, 1);
    put_u64_le(&mut bytes, 36, 2);
    put_u32_le(&mut bytes, 44, 4);
    put_u64_le(&mut bytes, 56, 3);
    let desc = descriptor.as_bytes();
    bytes[512..512 + desc.len()].copy_from_slice(desc);
    put_u32_le(&mut bytes, 1536, 4);
    put_u32_le(&mut bytes, 2048, 5);
    bytes
}

fn build_qcow2(backing: &str, snapshot_name: &str) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x3000];
    bytes[0..4].copy_from_slice(b"QFI\xfb");
    put_u32_be(&mut bytes, 4, 3);
    put_u64_be(&mut bytes, 8, 512);
    put_u32_be(&mut bytes, 16, backing.len() as u32);
    bytes[512..512 + backing.len()].copy_from_slice(backing.as_bytes());
    put_u32_be(&mut bytes, 20, 9);
    put_u64_be(&mut bytes, 24, 128 * 1024);
    put_u32_be(&mut bytes, 36, 4);
    put_u64_be(&mut bytes, 40, 1024);
    put_u64_be(&mut bytes, 48, 1536);
    put_u32_be(&mut bytes, 56, 1);
    put_u32_be(&mut bytes, 60, 1);
    put_u64_be(&mut bytes, 64, 2048);
    put_u64_be(&mut bytes, 72, 0);
    put_u64_be(&mut bytes, 80, 1);
    put_u32_be(&mut bytes, 96, 4);
    put_u32_be(&mut bytes, 100, 104);
    put_u64_be(&mut bytes, 1024, (1u64 << 63) | 0x1000);
    put_u64_be(&mut bytes, 1536, 0x1000);
    put_u64_be(&mut bytes, 2048, 2304);
    let header = &mut bytes[2304..2344];
    put_u64_be(header, 0, 0x1000);
    put_u32_be(header, 8, 1);
    put_u16_be(header, 12, 3);
    put_u16_be(header, 14, snapshot_name.len() as u16);
    put_u32_be(header, 16, 1);
    bytes[2344..2347].copy_from_slice(b"sn1");
    let start = 2347;
    bytes[start..start + snapshot_name.len()].copy_from_slice(snapshot_name.as_bytes());
    bytes
}

fn build_sparse(fill_value: u32, raw_byte: u8) -> Vec<u8> {
    let raw = vec![raw_byte; 4096];
    let fill = fill_value.to_le_bytes().to_vec();
    let chunks: [&[u8]; 2] = [&raw, &fill];
    let mut bytes = Vec::new();
    let mut header = [0u8; 28];
    put_u32_le(&mut header, 0, 0xed26_ff3a);
    put_u16_le(&mut header, 4, 1);
    put_u16_le(&mut header, 8, 28);
    put_u16_le(&mut header, 10, 12);
    put_u32_le(&mut header, 12, 4096);
    put_u32_le(&mut header, 16, 2);
    put_u32_le(&mut header, 20, 2);
    bytes.extend_from_slice(&header);
    for (index, payload) in chunks.iter().enumerate() {
        let chunk_type: u16 = if index == 0 { 0xcac1 } else { 0xcac2 };
        let blocks: u32 = 1;
        bytes.extend_from_slice(&chunk_type.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&blocks.to_le_bytes());
        bytes.extend_from_slice(&((12 + payload.len()) as u32).to_le_bytes());
        bytes.extend_from_slice(payload);
    }
    bytes
}

fn build_erofs(volume_name: &str, file_name: &str) -> Vec<u8> {
    let mut bytes = vec![0u8; 16384];
    let sb = &mut bytes[1024..1024 + 128];
    sb[0..4].copy_from_slice(b"\xe2\xe1\xf5\xe0");
    sb[12] = 12;
    put_u64_le(sb, 16, 3);
    put_u32_le(sb, 36, 4);
    put_u32_le(sb, 40, 2);
    let volume = volume_name.as_bytes();
    let len = volume.len().min(15);
    sb[64..64 + len].copy_from_slice(&volume[..len]);
    let inode = &mut bytes[2 * 4096..2 * 4096 + 32];
    put_u16_le(inode, 4, 0o040755);
    put_u16_le(inode, 6, 2);
    let mut block = vec![0u8; 4096];
    let directory_size = (39 + file_name.len()) as u32;
    put_u32_le(inode, 8, directory_size);
    put_u32_le(inode, 16, 3);
    put_u32_le(inode, 20, 1);
    let entries: [(&str, u64, u8, usize); 3] =
        [(".", 0, 2, 36), ("..", 0, 2, 37), (file_name, 42, 1, 39)];
    for (index, (name, nid, file_type, name_offset)) in entries.iter().enumerate() {
        let offset = index * 12;
        put_u64_le(&mut block, offset, *nid);
        put_u16_le(&mut block, offset + 8, *name_offset as u16);
        block[offset + 10] = *file_type;
        block[*name_offset..*name_offset + name.len()].copy_from_slice(name.as_bytes());
    }
    bytes[3 * 4096..4 * 4096].copy_from_slice(&block);
    bytes
}

fn write_pair(
    dir: &std::path::Path,
    left_name: &str,
    right_name: &str,
    left: &[u8],
    right: &[u8],
) -> (PathBuf, PathBuf) {
    let left_path = dir.join(left_name);
    let right_path = dir.join(right_name);
    std::fs::write(&left_path, left).unwrap();
    std::fs::write(&right_path, right).unwrap();
    (left_path, right_path)
}

type FormatCase = (&'static str, Vec<u8>, Vec<u8>, &'static str, &'static str);

fn format_cases() -> Vec<FormatCase> {
    vec![
        (
            "disk.wim",
            build_wim("Old Image", 2),
            build_wim("New Image", 3),
            "wim",
            "$.images[0].name",
        ),
        (
            "disk.vhd",
            build_fixed_vhd(1024),
            build_fixed_vhd(2048),
            "vhd",
            "$.virtual_size",
        ),
        (
            "disk.vhdx",
            build_vhdx(0x0100_0000),
            build_vhdx(0x0200_0000),
            "vhdx",
            "$.metadata.virtual_disk_size",
        ),
        (
            "disk.vmdk",
            build_vmdk(0x1111_2222, 4),
            build_vmdk(0x3333_4444, 8),
            "vmdk",
            "$.descriptor.cid",
        ),
        (
            "disk.qcow2",
            build_qcow2("base-old.qcow2", "old-snap"),
            build_qcow2("base-new.qcow2", "new-snap"),
            "qcow2",
            "$.backing_file",
        ),
        (
            "disk.simg",
            build_sparse(0x1111_2222, 0xAA),
            build_sparse(0x3333_4444, 0xBB),
            "android-sparse",
            "$.chunks[0].sha256",
        ),
        (
            "disk.erofs",
            build_erofs("oldvol", "old.txt"),
            build_erofs("newvol", "new.txt"),
            "erofs",
            "$.root_directory.entries[2].name",
        ),
    ]
}

#[test]
fn compares_disk_image_formats_semantically_and_handles_equality() {
    let dir = tempfile::tempdir().unwrap();
    for (file_name, old, new, expected_format, expected_path) in format_cases() {
        let (left, right) = write_pair(
            dir.path(),
            &format!("old-{file_name}"),
            &format!("new-{file_name}"),
            &old,
            &new,
        );
        let report = engine().compare(&left, &right).unwrap();
        assert_eq!(
            report.status,
            DiffStatus::Different,
            "{expected_format}: warnings={:?}",
            report.warnings
        );
        assert!(
            report.warnings.is_empty(),
            "{expected_format} unexpectedly fell back: {:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, expected_format);
                assert!(
                    diff.changes
                        .iter()
                        .any(|change| change.path == expected_path),
                    "{expected_format}: missing change {expected_path}: {:?}",
                    diff.changes
                        .iter()
                        .map(|change| &change.path)
                        .collect::<Vec<_>>()
                );
            }
            other => panic!("expected structured diff for {expected_format}, got {other:?}"),
        }

        let equal = engine().compare(&left, &left).unwrap();
        assert_eq!(
            equal.status,
            DiffStatus::Equal,
            "{expected_format} self compare"
        );
    }
}

#[test]
fn malformed_disk_images_fall_back_to_binary() {
    let dir = tempfile::tempdir().unwrap();
    for extension in ["wim", "vhd", "vhdx", "vmdk", "qcow2", "simg", "erofs"] {
        let left = dir.path().join(format!("broken-left.{extension}"));
        let right = dir.path().join(format!("broken-right.{extension}"));
        std::fs::write(&left, b"not a valid disk image").unwrap();
        std::fs::write(&right, b"another invalid disk image").unwrap();
        let report = engine().compare(&left, &right).unwrap();
        assert_eq!(report.status, DiffStatus::Different, "{extension}");
        assert!(
            matches!(report.root.body, DiffBody::Binary(_)),
            "{extension}: expected binary fallback, got {:?}",
            report.root.body
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("falling back to binary")),
            "{extension}: warnings={:?}",
            report.warnings
        );
    }
}

#[test]
fn disk_image_formats_work_in_lazy_mode() {
    let mut options = DiffOptions::default();
    options.lazy = true;
    options.jobs = 1;
    let lazy = DiffEngine::new(options);
    let dir = tempfile::tempdir().unwrap();
    for (file_name, old, new, expected_format, _) in format_cases() {
        let (left, right) = write_pair(
            dir.path(),
            &format!("lazy-old-{file_name}"),
            &format!("lazy-new-{file_name}"),
            &old,
            &new,
        );
        let report = lazy.compare(&left, &right).unwrap();
        assert_eq!(report.status, DiffStatus::Different, "{expected_format}");
        assert!(
            report.warnings.is_empty(),
            "{expected_format}: {:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => assert_eq!(diff.format, expected_format),
            other => panic!("expected structured diff for {expected_format}, got {other:?}"),
        }
    }
}
