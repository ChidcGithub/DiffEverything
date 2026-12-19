//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use base64::Engine as _;

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fixtures")
        .join("packages")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

#[test]
fn rejects_unknown_package_payloads() {
    assert!(parse_squashfs(b"not squashfs").is_err());
    assert!(parse_appimage(b"not an elf").is_err());
    assert!(parse_msix(b"not a zip").is_err());
    assert!(parse_ext4(b"not ext4").is_err());
    assert!(parse_dmg(b"not a dmg").is_err());
}

#[test]
fn flatpak_reference_ini_handles_bom_and_duplicate_sections() {
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(b"[Flatpak Ref]\nName=com.example.App\n[Flatpak Ref]\nBranch=stable\n");
    let value = parse_flatpak(&bytes).unwrap();
    assert_eq!(value["format"], "flatpak");
    assert_eq!(value["kind"], "reference");
    assert_eq!(value["ini"]["Flatpak Ref"]["Name"], "com.example.App");
    assert_eq!(value["ini"]["Flatpak Ref"]["Branch"], "stable");
}

#[test]
fn flatpak_ini_parser_preserves_root_keys_and_merges_sections() {
    let value = parse_ini_value("Root=root\n[Sec]\nA=1\n[Sec]\nB=2\n");
    assert_eq!(value["Root"], "root");
    assert_eq!(value["Sec"]["A"], "1");
    assert_eq!(value["Sec"]["B"], "2");
}

#[test]
fn flatpak_bundle_extracts_refs_commits_and_metadata_beyond_string_cap() {
    let mut bytes = Vec::new();
    for index in 0..600 {
        bytes.extend_from_slice(format!("filler-{index:04}\0").as_bytes());
    }
    let commit = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let uppercase_commit = "FEDCBA9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    bytes.extend_from_slice(
        format!(
            "ref=app/com.example.App/x86_64/stable\0commit={commit}\0runtime/org.example.Platform/aarch64/24.08\0{uppercase_commit}\0metadata=name:com.example.App;runtime=org.example.Platform/x86_64/24.08\0"
        )
        .as_bytes(),
    );
    bytes.extend_from_slice(&[0; 2]);
    bytes.extend_from_slice(&vec![b'a'; MAX_FLATPAK_STRING_BYTES + 100]);

    let value = parse_flatpak(&bytes).unwrap();
    assert_eq!(value["format"], "flatpak");
    assert_eq!(value["kind"], "bundle");
    assert_eq!(
        value["refs"],
        serde_json::json!([
            "app/com.example.App/x86_64/stable",
            "runtime/org.example.Platform/aarch64/24.08"
        ])
    );
    assert_eq!(
        value["commits"],
        serde_json::json!([commit, uppercase_commit.to_ascii_lowercase()])
    );
    assert_eq!(value["metadata_fields"]["name"], "com.example.App");
    assert_eq!(
        value["metadata_fields"]["runtime"],
        "org.example.Platform/x86_64/24.08"
    );
    let metadata = value["metadata"].as_array().unwrap();
    assert!(
        metadata
            .iter()
            .any(|entry| entry.as_str().unwrap().starts_with("metadata="))
    );
    assert!(
        !metadata
            .iter()
            .any(|entry| entry.as_str().unwrap().starts_with("commit="))
    );
    assert!(
        !value["refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry.as_str().unwrap().contains("metadata="))
    );
    let strings = value["strings"].as_array().unwrap();
    assert_eq!(strings.len(), MAX_FLATPAK_STRINGS);
    assert!(
        strings
            .iter()
            .all(|entry| entry.as_str().unwrap().len() <= MAX_FLATPAK_STRING_BYTES)
    );
}

#[test]
fn flatpak_fixtures_expose_prefixed_refs_and_commits() {
    let old = parse_flatpak(&fixture("old.flatpak")).unwrap();
    let new = parse_flatpak(&fixture("new.flatpak")).unwrap();
    assert_eq!(old["refs"][0], "app/com.example.App/x86_64/stable");
    assert_eq!(new["refs"][0], "app/com.example.App/x86_64/beta");
    assert_eq!(
        old["commits"][0],
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    );
    assert_ne!(old["commits"][0], new["commits"][0]);
    assert_eq!(old["metadata_fields"]["name"], "com.example.App");
    assert_eq!(new["metadata_fields"]["name"], "com.example.App");
}

fn build_dmg_with_plist(plist: &str, data_fork: &[u8]) -> Vec<u8> {
    let mut image = Vec::new();
    image.extend_from_slice(data_fork);
    let plist_offset = image.len() as u64;
    image.extend_from_slice(plist.as_bytes());
    let mut koly = vec![0u8; 512];
    koly[0..4].copy_from_slice(b"koly");
    koly[4..8].copy_from_slice(&4u32.to_be_bytes());
    koly[8..12].copy_from_slice(&512u32.to_be_bytes());
    koly[32..40].copy_from_slice(&(data_fork.len() as u64).to_be_bytes());
    koly[216..224].copy_from_slice(&plist_offset.to_be_bytes());
    koly[224..232].copy_from_slice(&(plist.len() as u64).to_be_bytes());
    image.extend_from_slice(&koly);
    image
}

fn dmg_plist_with_mish_data(data: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>resource-fork</key><dict><key>blkx</key><array><dict>
<key>Attributes</key><string>0x0050</string>
<key>Data</key><data>{encoded}</data>
<key>ID</key><string>0</string>
<key>Name</key><string>Test</string>
</dict></array></dict></dict></plist>"#
    )
}

fn mish_header(block_count: u32, runs: &[(u32, u64, u64)]) -> Vec<u8> {
    let mut data = vec![0u8; 204 + runs.len() * 40];
    data[0..4].copy_from_slice(b"mish");
    data[4..8].copy_from_slice(&1u32.to_be_bytes());
    data[200..204].copy_from_slice(&block_count.to_be_bytes());
    for (index, &(block_type, compressed_offset, compressed_length)) in runs.iter().enumerate() {
        let start = 204 + index * 40;
        data[start..start + 4].copy_from_slice(&block_type.to_be_bytes());
        data[start + 24..start + 32].copy_from_slice(&compressed_offset.to_be_bytes());
        data[start + 32..start + 40].copy_from_slice(&compressed_length.to_be_bytes());
    }
    data
}

#[test]
fn dmg_rejects_impossible_fork_ranges_and_mish_counts() {
    let mut truncated_mish = vec![0u8; 204];
    truncated_mish[0..4].copy_from_slice(b"mish");
    truncated_mish[200..204].copy_from_slice(&u32::MAX.to_be_bytes());
    let image = build_dmg_with_plist(&dmg_plist_with_mish_data(&truncated_mish), &[]);
    let error = parse_dmg(&image).unwrap_err();
    assert!(error.contains("block runs"), "{error}");

    let out_of_range_mish = mish_header(1, &[(0x8000_0005, 0, 100)]);
    let image = build_dmg_with_plist(&dmg_plist_with_mish_data(&out_of_range_mish), &[0; 10]);
    let error = parse_dmg(&image).unwrap_err();
    assert!(error.contains("compressed range"), "{error}");

    let mut dmg = fixture("old.dmg");
    let koly_start = dmg.len() - 512;
    dmg[koly_start + 24..koly_start + 32].copy_from_slice(&u64::MAX.to_be_bytes());
    dmg[koly_start + 32..koly_start + 40].copy_from_slice(&100u64.to_be_bytes());
    let error = parse_dmg(&dmg).unwrap_err();
    assert!(
        error.contains("overflows") || error.contains("exceeds"),
        "{error}"
    );
}

#[test]
fn dmg_fixture_exposes_validated_block_maps_and_partitions() {
    let value = parse_dmg(&fixture("old.dmg")).unwrap();
    assert_eq!(value["format"], "dmg");
    assert_eq!(value["koly"]["data_fork_length"], 40);
    assert_eq!(value["partitions"][0]["name"], "OldVolume");
    assert_eq!(value["block_maps"][0]["name"], "OldVolume");
    assert_eq!(value["block_maps"][0]["block_count"], 2);
    assert_eq!(value["block_maps"][0]["block_runs"][0]["type"], "Zlib");
}

fn write_u16_le(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32_le(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

const EXT4_BLOCK_SIZE: usize = 1024;
const EXT4_INODE_SIZE: usize = 1024;
const EXT4_INODE_TABLE_BLOCK: u32 = 4;

struct TestInode<'a> {
    number: u32,
    mode: u16,
    uid: u32,
    gid: u32,
    size: u64,
    mtime: u32,
    flags: u32,
    links: u16,
    data_block: Option<u32>,
    short_symlink: Option<&'a [u8]>,
    xattrs: &'a [(String, Vec<u8>)],
}

fn write_test_inode(image: &mut [u8], inode: &TestInode<'_>) {
    let offset = EXT4_INODE_TABLE_BLOCK as usize * EXT4_BLOCK_SIZE
        + (inode.number as usize - 1) * EXT4_INODE_SIZE;
    let data = &mut image[offset..offset + EXT4_INODE_SIZE];
    write_u16_le(data, 0x00, inode.mode);
    write_u16_le(data, 0x02, (inode.uid & 0xffff) as u16);
    write_u32_le(data, 0x04, inode.size as u32);
    write_u32_le(data, 0x0c, inode.mtime);
    write_u32_le(data, 0x10, inode.mtime);
    write_u16_le(data, 0x18, (inode.gid & 0xffff) as u16);
    write_u16_le(data, 0x1a, inode.links);
    write_u32_le(data, 0x20, inode.flags);
    write_u32_le(data, 0x6c, (inode.size >> 32) as u32);
    write_u16_le(data, 0x78, (inode.uid >> 16) as u16);
    write_u16_le(data, 0x7a, (inode.gid >> 16) as u16);
    if let Some(target) = inode.short_symlink {
        data[0x28..0x28 + target.len()].copy_from_slice(target);
    } else if let Some(block) = inode.data_block {
        let core = &mut data[0x28..0x28 + 60];
        core[0] = 0x0a;
        core[1] = 0xf3;
        write_u16_le(core, 2, 1);
        write_u16_le(core, 4, 4);
        write_u16_le(core, 6, 0);
        write_u32_le(core, 12, 0);
        write_u16_le(core, 16, 1);
        write_u16_le(core, 18, 0);
        write_u32_le(core, 20, block);
    }
    if !inode.xattrs.is_empty() {
        data[128..132].copy_from_slice(&0xEA02_0000u32.to_le_bytes());
        let table = &mut data[132..];
        let mut prepared = Vec::new();
        let mut cursor = 0usize;
        for (name, value) in inode.xattrs {
            let (prefix, suffix) = if let Some(suffix) = name.strip_prefix("user.") {
                (1u8, suffix)
            } else if let Some(suffix) = name.strip_prefix("security.") {
                (6u8, suffix)
            } else if let Some(suffix) = name.strip_prefix("trusted.") {
                (4u8, suffix)
            } else {
                (0u8, name.as_str())
            };
            let entry_len = (16 + suffix.len() + 3) & !3;
            prepared.push((cursor, prefix, suffix, value, entry_len));
            cursor += entry_len;
        }
        let mut value_cursor = (cursor + 16 + 3) & !3;
        for (entry_offset, prefix, suffix, value, _) in prepared {
            let header = &mut table[entry_offset..entry_offset + 16];
            header[0] = suffix.len() as u8;
            header[1] = prefix;
            write_u16_le(header, 2, value_cursor as u16);
            write_u32_le(header, 4, 0);
            write_u32_le(header, 8, value.len() as u32);
            table[entry_offset + 16..entry_offset + 16 + suffix.len()]
                .copy_from_slice(suffix.as_bytes());
            table[value_cursor..value_cursor + value.len()].copy_from_slice(value);
            value_cursor += value.len();
        }
    }
}

fn write_dir_block(image: &mut [u8], block: u32, records: &[(u32, &str, u8)]) {
    let mut data = vec![0u8; EXT4_BLOCK_SIZE];
    let mut offset = 0usize;
    for (index, &(inode, name, file_type)) in records.iter().enumerate() {
        let base = 8 + name.len();
        let rec_len = if index + 1 == records.len() {
            EXT4_BLOCK_SIZE - offset
        } else {
            (base + 3) & !3
        };
        write_u32_le(&mut data, offset, inode);
        write_u16_le(&mut data, offset + 4, rec_len as u16);
        data[offset + 6] = name.len() as u8;
        data[offset + 7] = file_type;
        data[offset + 8..offset + 8 + name.len()].copy_from_slice(name.as_bytes());
        offset += rec_len;
    }
    let start = block as usize * EXT4_BLOCK_SIZE;
    image[start..start + EXT4_BLOCK_SIZE].copy_from_slice(&data);
}

fn build_ext4_image(
    xattr_count: usize,
    cycle_root: bool,
    root_size_override: Option<u64>,
    file_size_override: Option<u64>,
) -> Vec<u8> {
    let mut image = vec![0u8; 16 * EXT4_BLOCK_SIZE];
    let superblock = &mut image[1024..2048];
    write_u32_le(superblock, 0x00, 8);
    write_u32_le(superblock, 0x04, 16);
    write_u32_le(superblock, 0x14, 1);
    write_u32_le(superblock, 0x18, 0);
    write_u32_le(superblock, 0x20, 8192);
    write_u32_le(superblock, 0x28, 8);
    write_u16_le(superblock, 0x38, 0xef53);
    write_u16_le(superblock, 0x3a, 1);
    write_u32_le(superblock, 0x48, 0);
    write_u32_le(superblock, 0x4c, 1);
    write_u32_le(superblock, 0x54, 11);
    write_u16_le(superblock, 0x58, EXT4_INODE_SIZE as u16);
    write_u32_le(superblock, 0x5c, 0x8);
    write_u32_le(superblock, 0x60, 0x42);
    write_u32_le(superblock, 0x64, 0);
    let group = &mut image[2048..2080];
    write_u32_le(group, 8, EXT4_INODE_TABLE_BLOCK);

    let file_content = b"hello ext4\n";
    let nested_content = b"nested data";
    let symlink_target = b"file.txt";
    let mut xattrs = Vec::new();
    for index in 0..xattr_count {
        xattrs.push((
            format!("user.k{index:02}"),
            vec![index as u8, 0xffu8.wrapping_sub(index as u8)],
        ));
    }
    let root_size = root_size_override.unwrap_or(EXT4_BLOCK_SIZE as u64);
    let file_size = file_size_override.unwrap_or(file_content.len() as u64);
    let inodes = [
        TestInode {
            number: 2,
            mode: 0x41ed,
            uid: 0,
            gid: 0,
            size: root_size,
            mtime: 1_700_000_000,
            flags: 0x80000,
            links: 3,
            data_block: Some(12),
            short_symlink: None,
            xattrs: &[],
        },
        TestInode {
            number: 3,
            mode: 0x81a0,
            uid: 1234,
            gid: 5678,
            size: file_size,
            mtime: 1_700_000_123,
            flags: 0x80000,
            links: 1,
            data_block: Some(13),
            short_symlink: None,
            xattrs: &xattrs,
        },
        TestInode {
            number: 4,
            mode: 0xa1ff,
            uid: 0,
            gid: 0,
            size: symlink_target.len() as u64,
            mtime: 1_700_000_456,
            flags: 0,
            links: 1,
            data_block: None,
            short_symlink: Some(symlink_target),
            xattrs: &[],
        },
        TestInode {
            number: 5,
            mode: 0x41ed,
            uid: 0,
            gid: 0,
            size: EXT4_BLOCK_SIZE as u64,
            mtime: 1_700_000_789,
            flags: 0x80000,
            links: 2,
            data_block: Some(14),
            short_symlink: None,
            xattrs: &[],
        },
        TestInode {
            number: 6,
            mode: 0x8180,
            uid: 0,
            gid: 0,
            size: nested_content.len() as u64,
            mtime: 1_700_000_999,
            flags: 0x80000,
            links: 1,
            data_block: Some(15),
            short_symlink: None,
            xattrs: &[],
        },
    ];
    for inode in &inodes {
        write_test_inode(&mut image, inode);
    }
    let mut root_records = vec![
        (2, ".", 2),
        (2, "..", 2),
        (3, "file.txt", 1),
        (4, "link", 7),
        (5, "sub", 2),
    ];
    if cycle_root {
        root_records.push((2, "loop", 2));
    }
    write_dir_block(&mut image, 12, &root_records);
    let file_start = 13 * EXT4_BLOCK_SIZE;
    image[file_start..file_start + file_content.len()].copy_from_slice(file_content);
    write_dir_block(
        &mut image,
        14,
        &[(5, ".", 2), (2, "..", 2), (6, "nested", 1)],
    );
    let nested_start = 15 * EXT4_BLOCK_SIZE;
    image[nested_start..nested_start + nested_content.len()].copy_from_slice(nested_content);
    image
}

#[test]
fn ext4_parses_entry_metadata_xattrs_and_symlinks_without_truncation() {
    let xattr_count = 33;
    let image = build_ext4_image(xattr_count, false, None, None);
    let value = parse_ext4(&image).unwrap();
    assert_eq!(value["format"], "ext4");
    let entries = value["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 5);
    let file = entries
        .iter()
        .find(|entry| entry["type"] == "file" && entry["size"] == 11 && entry["uid"] == 1234)
        .expect("regular file entry");
    assert_eq!(file["mode"], "0640");
    assert_eq!(file["gid"], 5678);
    assert_eq!(file["actual_size"], 11);
    assert_eq!(file["text"], "hello ext4\n");
    let xattrs = file["xattrs"].as_object().unwrap();
    assert_eq!(xattrs.len(), xattr_count);
    let keys = xattrs.keys().cloned().collect::<Vec<_>>();
    let mut sorted_keys = keys.clone();
    sorted_keys.sort();
    assert_eq!(keys, sorted_keys);
    assert_eq!(xattrs["user.k00"], "00ff");
    assert_eq!(xattrs["user.k32"], hex(&[32u8, 0xffu8.wrapping_sub(32)]));
    let symlink = entries
        .iter()
        .find(|entry| entry["type"] == "symlink")
        .unwrap();
    assert_eq!(symlink["target"], "file.txt");
    assert_eq!(symlink["mode"], "0777");
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry["type"] == "dir")
            .count(),
        2
    );
    let nested = entries
        .iter()
        .find(|entry| entry["type"] == "file" && entry["uid"] == 0)
        .unwrap();
    assert_eq!(nested["text"], "nested data");
    assert_eq!(parse_ext4(&image).unwrap(), value);
}

#[test]
fn ext4_rejects_directory_cycles_and_oversized_entries() {
    let cyclic = build_ext4_image(0, true, None, None);
    let error = parse_ext4(&cyclic).unwrap_err();
    assert!(
        error.contains("cycle") || error.contains("repeated"),
        "{error}"
    );

    let oversized_dir = build_ext4_image(0, false, Some(MAX_EXT4_DIR_BYTES + 1), None);
    let error = parse_ext4(&oversized_dir).unwrap_err();
    assert!(error.contains("directory size"), "{error}");

    let oversized_file = build_ext4_image(0, false, None, Some(MAX_STORED_FILE_BYTES as u64 + 1));
    let error = parse_ext4(&oversized_file).unwrap_err();
    assert!(error.contains("semantic-diff limit"), "{error}");
}

#[test]
fn ext4_fixtures_parse_and_differ_semantically() {
    let old = parse_ext4(&fixture("old.ext4")).unwrap();
    let new = parse_ext4(&fixture("new.ext4")).unwrap();
    assert_eq!(old["format"], "ext4");
    assert!(old["entries"].as_array().unwrap().len() >= 2);
    assert!(old["entries"][1]["text"].is_string());
    assert_ne!(old["entries"], new["entries"]);
}
