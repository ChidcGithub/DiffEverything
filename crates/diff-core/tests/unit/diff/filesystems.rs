//! Unit tests for bounded FAT/NTFS/HFS image parsers.

use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;

use malicious::{FieldSpec, MalformedCorpus, MalformedKind};

fn put_u16_le(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32_le(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64_le(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn put_u16_be(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
}

fn put_u32_be(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn put_u64_be(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
}

fn fat_short_checksum(name: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for byte in name {
        sum = sum.rotate_right(1).wrapping_add(*byte);
    }
    sum
}

fn set_fat12_entry(fat: &mut [u8], cluster: usize, value: u16) {
    let offset = cluster + cluster / 2;
    if cluster.is_multiple_of(2) {
        fat[offset] = value as u8;
        fat[offset + 1] = (fat[offset + 1] & 0xf0) | ((value >> 8) as u8 & 0x0f);
    } else {
        fat[offset] = (fat[offset] & 0x0f) | ((value << 4) as u8 & 0xf0);
        fat[offset + 1] = (value >> 4) as u8;
    }
}

fn write_dos_times(entry: &mut [u8; 32], date: u16, time: u16) {
    put_u16_le(entry, 14, time);
    put_u16_le(entry, 16, date);
    put_u16_le(entry, 18, date);
    put_u16_le(entry, 22, time);
    put_u16_le(entry, 24, date);
}

fn fat12_tree_payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| ((index * 37 + 11) % 256) as u8)
        .collect()
}

fn build_fat12_tree_image() -> Vec<u8> {
    let mut image = vec![0u8; 64 * 512];
    image[0] = 0xeb;
    image[1] = 0x3c;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"MSDOS5.0");
    put_u16_le(&mut image, 11, 512);
    image[13] = 1;
    put_u16_le(&mut image, 14, 1);
    image[16] = 1;
    put_u16_le(&mut image, 17, 16);
    put_u16_le(&mut image, 19, 64);
    image[21] = 0xf8;
    put_u16_le(&mut image, 22, 1);
    put_u16_le(&mut image, 24, 18);
    put_u16_le(&mut image, 26, 2);
    image[36] = 0x80;
    image[38] = 0x29;
    put_u32_le(&mut image, 39, 0x5152_5354);
    image[43..54].copy_from_slice(b"TREEVOL    ");
    image[54..62].copy_from_slice(b"FAT12   ");
    put_u16_le(&mut image, 510, 0xaa55);

    let fat = &mut image[512..1024];
    set_fat12_entry(fat, 0, 0xff8);
    set_fat12_entry(fat, 1, 0xfff);
    set_fat12_entry(fat, 2, 0xfff); // SUBDIR cluster
    set_fat12_entry(fat, 3, 4);
    set_fat12_entry(fat, 4, 5);
    set_fat12_entry(fat, 5, 0xfff); // FILE.BIN chain end
    set_fat12_entry(fat, 6, 0xfff); // ROOT.TXT cluster end

    let dos_date: u16 = (((2024 - 1980) << 9) | (5 << 5) | 6) as u16;
    let dos_time: u16 = ((7 << 11) | (8 << 5) | (10 / 2)) as u16;
    let root = 1024usize;
    let mut subdir = [0u8; 32];
    subdir[0..11].copy_from_slice(b"SUBDIR     ");
    subdir[11] = 0x10;
    write_dos_times(&mut subdir, dos_date, dos_time);
    put_u16_le(&mut subdir, 26, 2);
    image[root..root + 32].copy_from_slice(&subdir);

    let mut root_file = [0u8; 32];
    root_file[0..11].copy_from_slice(b"ROOT    TXT");
    root_file[11] = 0x20;
    write_dos_times(&mut root_file, dos_date, dos_time);
    put_u16_le(&mut root_file, 26, 6);
    put_u32_le(&mut root_file, 28, 5);
    image[root + 32..root + 64].copy_from_slice(&root_file);

    let evil_short = *b"EVIL~1  TXT";
    let checksum = fat_short_checksum(&evil_short);
    let mut lfn = [0u8; 32];
    lfn[0] = 0x41;
    lfn[11] = 0x0f;
    lfn[13] = checksum;
    let positions = [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
    let units: Vec<u16> = "../escape.txt".encode_utf16().collect();
    for (index, position) in positions.iter().enumerate() {
        let unit = units.get(index).copied().unwrap_or(0xffff);
        lfn[*position..*position + 2].copy_from_slice(&unit.to_le_bytes());
    }
    image[root + 64..root + 96].copy_from_slice(&lfn);
    let mut evil = [0u8; 32];
    evil[0..11].copy_from_slice(&evil_short);
    evil[11] = 0x20;
    image[root + 96..root + 128].copy_from_slice(&evil);

    let subdir_data = 1536usize;
    let mut dot = [0u8; 32];
    dot[0..11].copy_from_slice(b".          ");
    dot[11] = 0x10;
    put_u16_le(&mut dot, 26, 2);
    image[subdir_data..subdir_data + 32].copy_from_slice(&dot);
    let mut dotdot = [0u8; 32];
    dotdot[0..11].copy_from_slice(b"..         ");
    dotdot[11] = 0x10;
    image[subdir_data + 32..subdir_data + 64].copy_from_slice(&dotdot);
    let mut file = [0u8; 32];
    file[0..11].copy_from_slice(b"FILE    BIN");
    file[11] = 0x21;
    write_dos_times(&mut file, dos_date, dos_time);
    put_u16_le(&mut file, 26, 3);
    put_u32_le(&mut file, 28, 1100);
    image[subdir_data + 64..subdir_data + 96].copy_from_slice(&file);

    let payload = fat12_tree_payload(1100);
    let file_start = 2048usize;
    let mut written = 0usize;
    let mut cluster = 3usize;
    while written < payload.len() {
        let offset = 1536 + (cluster - 2) * 512;
        let take = (payload.len() - written).min(512);
        image[offset..offset + take].copy_from_slice(&payload[written..written + take]);
        written += take;
        cluster += 1;
    }
    image[3584..3589].copy_from_slice(b"root!");
    let _ = file_start;
    image
}

#[test]
fn fat_traversal_walks_subdirectories_file_chains_and_rejects_unsafe_names() {
    let image = build_fat12_tree_image();
    let value = parse_fat(&image).unwrap();
    let traversal = &value["traversal"];
    assert_eq!(traversal["entry_count"], 3);
    assert_eq!(traversal["file_count"], 2);
    assert_eq!(traversal["directory_count"], 1);
    assert_eq!(traversal["truncated"], false);
    assert_eq!(traversal["unsafe_entries"], 1);
    assert_eq!(traversal["cycles"], 0);
    let entries = traversal["entries"].as_array().unwrap();
    let paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["ROOT.TXT", "SUBDIR", "SUBDIR/FILE.BIN"]);
    assert!(
        !paths
            .iter()
            .any(|path| path.contains("..") || path.starts_with('/'))
    );

    let root_file = &entries[0];
    assert_eq!(root_file["kind"], "file");
    assert_eq!(root_file["size"], 5);
    assert_eq!(root_file["modified"], "2024-05-06T07:08:10");
    assert_eq!(root_file["payload_sha256"], hex(&Sha256::digest(b"root!")));
    assert_eq!(root_file["payload_hashed_bytes"], 5);
    assert_eq!(root_file["payload_complete"], true);
    assert_eq!(root_file["preview_hex"], hex(b"root!"));
    assert!(
        root_file["attributes"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("archive"))
    );

    let subdir = &entries[1];
    assert_eq!(subdir["kind"], "directory");
    assert_eq!(subdir["directory"], true);
    assert_eq!(subdir["size"], 0);
    assert_eq!(subdir["modified"], "2024-05-06T07:08:10");

    let payload = fat12_tree_payload(1100);
    let file = &entries[2];
    assert_eq!(file["kind"], "file");
    assert_eq!(file["size"], 1100);
    assert_eq!(file["name"], "FILE.BIN");
    assert_eq!(file["payload_sha256"], hex(&Sha256::digest(&payload)));
    assert_eq!(file["payload_hashed_bytes"], 1100);
    assert_eq!(file["payload_complete"], true);
    assert_eq!(file["payload_truncated"], false);
    assert_eq!(file["preview_hex"], hex(&payload[..16]));
    assert_eq!(file["first_cluster"], 3);
    assert_eq!(file["modified"], "2024-05-06T07:08:10");
    let attributes = file["attributes"].as_array().unwrap();
    assert!(attributes.contains(&serde_json::json!("read-only")));
    assert!(attributes.contains(&serde_json::json!("archive")));
    // Existing root directory metadata fields remain intact.
    assert_eq!(value["root_directory"]["entry_count"], 3);
}

fn build_fat12_deep_dirs_image(depth: usize) -> Vec<u8> {
    let mut image = vec![0u8; 64 * 512];
    image[0] = 0xeb;
    image[1] = 0x3c;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"MSDOS5.0");
    put_u16_le(&mut image, 11, 512);
    image[13] = 1;
    put_u16_le(&mut image, 14, 1);
    image[16] = 1;
    put_u16_le(&mut image, 17, 16);
    put_u16_le(&mut image, 19, 64);
    image[21] = 0xf8;
    put_u16_le(&mut image, 22, 1);
    put_u16_le(&mut image, 24, 18);
    put_u16_le(&mut image, 26, 2);
    image[36] = 0x80;
    image[38] = 0x29;
    put_u32_le(&mut image, 39, 0x1111_2222);
    image[43..54].copy_from_slice(b"DEEPVOL    ");
    image[54..62].copy_from_slice(b"FAT12   ");
    put_u16_le(&mut image, 510, 0xaa55);
    let fat = &mut image[512..1024];
    set_fat12_entry(fat, 0, 0xff8);
    set_fat12_entry(fat, 1, 0xfff);
    for level in 0..depth {
        set_fat12_entry(fat, 2 + level, 0xfff);
    }
    let root = 1024usize;
    for level in 0..depth {
        let parent = if level == 0 {
            root
        } else {
            1536 + (level - 1) * 512
        };
        let mut entry = [0u8; 32];
        let name = format!("D{level:02}        ");
        entry[0..11].copy_from_slice(name.as_bytes());
        entry[11] = 0x10;
        put_u16_le(&mut entry, 26, (2 + level) as u16);
        image[parent..parent + 32].copy_from_slice(&entry);
    }
    image
}

fn build_fat32_many_root_entries_image(total_entries: usize) -> Vec<u8> {
    let clusters_needed = total_entries.div_ceil(16).max(1);
    let last_cluster = 2 + clusters_needed - 1;
    let total_sectors = 2 + clusters_needed + 8;
    let mut image = vec![0u8; total_sectors * 512];
    image[0] = 0xeb;
    image[1] = 0x58;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"MSWIN4.1");
    put_u16_le(&mut image, 11, 512);
    image[13] = 1;
    put_u16_le(&mut image, 14, 1);
    image[16] = 1;
    put_u16_le(&mut image, 17, 0);
    put_u16_le(&mut image, 19, 0);
    image[21] = 0xf8;
    put_u16_le(&mut image, 22, 0);
    put_u16_le(&mut image, 24, 63);
    put_u16_le(&mut image, 26, 255);
    put_u32_le(&mut image, 32, total_sectors as u32);
    put_u32_le(&mut image, 36, 1);
    put_u16_le(&mut image, 40, 0);
    put_u16_le(&mut image, 42, 0);
    put_u32_le(&mut image, 44, 2);
    put_u16_le(&mut image, 48, 1);
    put_u16_le(&mut image, 50, 0);
    image[64] = 0x80;
    image[66] = 0x29;
    put_u32_le(&mut image, 67, 0x0102_0304);
    image[71..82].copy_from_slice(b"MANYVOL    ");
    image[82..90].copy_from_slice(b"FAT32   ");
    put_u16_le(&mut image, 510, 0xaa55);
    let fat = 512usize;
    put_u32_le(&mut image, fat, 0x0fff_fff8);
    put_u32_le(&mut image, fat + 4, 0x0fff_ffff);
    for cluster in 2..=last_cluster {
        let value = if cluster < last_cluster {
            cluster as u32 + 1
        } else {
            0x0fff_ffff
        };
        put_u32_le(&mut image, fat + cluster * 4, value);
    }
    let data_start = 1024usize;
    for index in 0..total_entries {
        let cluster = 2 + index / 16;
        let offset = data_start + (cluster - 2) * 512 + (index % 16) * 32;
        let mut entry = [0u8; 32];
        let name = format!("F{index:04}   TXT");
        entry[0..11].copy_from_slice(name.as_bytes());
        entry[11] = 0x20;
        put_u32_le(&mut entry, 28, 0);
        image[offset..offset + 32].copy_from_slice(&entry);
    }
    image
}

#[test]
fn fat_traversal_handles_cycles_caps_and_truncated_payloads() {
    // A directory cluster chain loop is detected and bounded.
    let mut cyclic = build_fat12_tree_image();
    set_fat12_entry(&mut cyclic[512..1024], 2, 2);
    for byte in &mut cyclic[1536..2048] {
        *byte = 0xe5; // deleted entries so there is no end marker before the loop
    }
    let value = parse_fat(&cyclic).unwrap();
    assert_eq!(value["traversal"]["truncated"], true);
    assert!(value["traversal"]["cycles"].as_u64().unwrap() >= 1);
    assert!(
        value["traversal"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["path"] != "SUBDIR/FILE.BIN")
    );

    // A cyclic file chain reports an incomplete bounded payload digest.
    let mut file_cycle = build_fat12_tree_image();
    put_u32_le(&mut file_cycle, 1536 + 64 + 28, 2000);
    set_fat12_entry(&mut file_cycle[512..1024], 5, 3);
    let value = parse_fat(&file_cycle).unwrap();
    assert_eq!(value["traversal"]["truncated"], true);
    assert!(value["traversal"]["cycles"].as_u64().unwrap() >= 1);
    let file = value["traversal"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == "SUBDIR/FILE.BIN")
        .unwrap();
    assert_eq!(file["payload_complete"], false);
    assert_eq!(file["payload_truncated"], true);
    assert_eq!(file["payload_hashed_bytes"], 1536);
    assert_eq!(file["payload_size"], 2000);

    // Depth cap: 17 nested directories stop at the 16-level bound.
    let deep = build_fat12_deep_dirs_image(FS_TRAVERSAL_MAX_DEPTH + 1);
    let value = parse_fat(&deep).unwrap();
    let traversal = &value["traversal"];
    assert_eq!(traversal["entry_count"], FS_TRAVERSAL_MAX_DEPTH + 1);
    assert_eq!(traversal["directory_count"], FS_TRAVERSAL_MAX_DEPTH + 1);
    assert_eq!(traversal["truncated"], true);
    assert_eq!(traversal["depth_limit_hits"], 1);
    assert_eq!(traversal["max_depth_reached"], FS_TRAVERSAL_MAX_DEPTH);

    // Entry cap: 1040 root entries are truncated at the explicit traversal cap.
    let many = build_fat32_many_root_entries_image(FS_TRAVERSAL_MAX_ENTRIES + 16);
    let value = parse_fat(&many).unwrap();
    let traversal = &value["traversal"];
    assert_eq!(traversal["entry_count"], FS_TRAVERSAL_MAX_ENTRIES);
    assert_eq!(traversal["file_count"], FS_TRAVERSAL_MAX_ENTRIES);
    assert_eq!(traversal["truncated"], true);
    assert_eq!(
        value["root_directory"]["entry_count"],
        FS_TRAVERSAL_MAX_ENTRIES + 16
    );
}

fn build_fat12_image() -> Vec<u8> {
    let mut image = vec![0u8; 16 * 512];
    image[0] = 0xeb;
    image[1] = 0x3c;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"MSDOS5.0");
    put_u16_le(&mut image, 11, 512);
    image[13] = 1;
    put_u16_le(&mut image, 14, 1);
    image[16] = 1;
    put_u16_le(&mut image, 17, 16);
    put_u16_le(&mut image, 19, 16);
    image[21] = 0xf8;
    put_u16_le(&mut image, 22, 1);
    put_u16_le(&mut image, 24, 18);
    put_u16_le(&mut image, 26, 2);
    image[36] = 0x80;
    image[38] = 0x29;
    put_u32_le(&mut image, 39, 0x1234_5678);
    image[43..54].copy_from_slice(b"TESTVOL    ");
    image[54..62].copy_from_slice(b"FAT12   ");
    put_u16_le(&mut image, 510, 0xaa55);

    let fat_start = 512usize;
    let set_fat12 = |fat: &mut [u8], cluster: usize, value: u16| {
        let offset = cluster + cluster / 2;
        if cluster.is_multiple_of(2) {
            fat[offset] = value as u8;
            fat[offset + 1] = (fat[offset + 1] & 0xf0) | ((value >> 8) as u8 & 0x0f);
        } else {
            fat[offset] = (fat[offset] & 0x0f) | ((value << 4) as u8 & 0xf0);
            fat[offset + 1] = (value >> 4) as u8;
        }
    };
    let fat = &mut image[fat_start..fat_start + 512];
    set_fat12(fat, 0, 0xff8);
    set_fat12(fat, 1, 0xfff);
    set_fat12(fat, 2, 0xfff);
    set_fat12(fat, 3, 4);
    set_fat12(fat, 4, 5);
    set_fat12(fat, 5, 3);
    set_fat12(fat, 6, 0xff7);
    set_fat12(fat, 7, 0);
    set_fat12(fat, 8, 0xfff);

    let root = 1024usize;
    let short_name = *b"LONGFI~1TXT";
    let checksum = fat_short_checksum(&short_name);
    let mut lfn = [0u8; 32];
    lfn[0] = 0x41;
    lfn[11] = 0x0f;
    lfn[12] = 0;
    lfn[13] = checksum;
    let positions = [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
    let units: Vec<u16> = "Long File.txt".encode_utf16().collect();
    for (index, position) in positions.iter().enumerate() {
        let unit = units.get(index).copied().unwrap_or(0xffff);
        lfn[*position..*position + 2].copy_from_slice(&unit.to_le_bytes());
    }
    image[root..root + 32].copy_from_slice(&lfn);

    let mut entry = [0u8; 32];
    entry[0..11].copy_from_slice(&short_name);
    entry[11] = 0x20;
    let dos_date: u16 = (((2024 - 1980) << 9) | (5 << 5) | 6) as u16;
    let dos_time: u16 = ((7 << 11) | (8 << 5) | (10 / 2)) as u16;
    put_u16_le(&mut entry, 14, dos_time);
    put_u16_le(&mut entry, 16, dos_date);
    put_u16_le(&mut entry, 18, dos_date);
    put_u16_le(&mut entry, 22, dos_time);
    put_u16_le(&mut entry, 24, dos_date);
    put_u16_le(&mut entry, 26, 2);
    put_u32_le(&mut entry, 28, 123);
    image[root + 32..root + 64].copy_from_slice(&entry);

    let mut subdir = [0u8; 32];
    subdir[0..11].copy_from_slice(b"SUBDIR     ");
    subdir[11] = 0x10;
    put_u16_le(&mut subdir, 26, 3);
    image[root + 64..root + 96].copy_from_slice(&subdir);
    image
}

#[test]
fn fat12_parser_reports_bpb_fat_summary_lfn_and_cycle() {
    let image = build_fat12_image();
    assert!(is_fat_boot(&image, "disk.img"));
    let value = parse_fat(&image).unwrap();
    assert_eq!(value["format"], "fat");
    assert_eq!(value["boot_sector"]["fat_type"], "FAT12");
    assert_eq!(value["boot_sector"]["volume_label"], "TESTVOL");
    assert_eq!(value["boot_sector"]["volume_id"], "12345678");
    assert_eq!(value["boot_sector"]["bytes_per_sector"], 512);
    assert_eq!(value["boot_sector"]["cluster_count"], 13);
    assert_eq!(value["fat"]["clusters"], 13);
    assert_eq!(value["fat"]["free"], 7);
    assert_eq!(value["fat"]["used"], 5);
    assert_eq!(value["fat"]["eof"], 2);
    assert_eq!(value["fat"]["bad"], 1);
    assert_eq!(value["fat"]["cycle_count"], 1);
    assert_eq!(value["fat"]["cycle_examples"], serde_json::json!([3]));
    assert_eq!(value["fat"]["truncated"], false);

    let root = &value["root_directory"];
    assert_eq!(root["entry_count"], 2);
    assert_eq!(root["truncated"], false);
    let file = &root["entries"][0];
    assert_eq!(file["name"], "Long File.txt");
    assert_eq!(file["short_name"], "LONGFI~1.TXT");
    assert_eq!(file["size"], 123);
    assert_eq!(file["first_cluster"], 2);
    assert_eq!(file["directory"], false);
    assert_eq!(file["modified"], "2024-05-06T07:08:10");
    assert_eq!(file["created"], "2024-05-06T07:08:10");
    assert!(
        file["attributes"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("archive"))
    );
    assert!(file["raw_sha256"].is_string());
    let subdir = &root["entries"][1];
    assert_eq!(subdir["name"], "SUBDIR");
    assert_eq!(subdir["first_cluster"], 3);
    assert_eq!(subdir["directory"], true);
}

fn build_fat16_image() -> Vec<u8> {
    let total_sectors: u32 = 4104;
    let mut image = vec![0u8; total_sectors as usize * 512];
    image[0] = 0xeb;
    image[1] = 0x3c;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"MSWIN4.1");
    put_u16_le(&mut image, 11, 512);
    image[13] = 1;
    put_u16_le(&mut image, 14, 1);
    image[16] = 1;
    put_u16_le(&mut image, 17, 16);
    put_u16_le(&mut image, 19, 4104);
    image[21] = 0xf8;
    put_u16_le(&mut image, 22, 17);
    put_u16_le(&mut image, 24, 63);
    put_u16_le(&mut image, 26, 255);
    image[36] = 0x80;
    image[38] = 0x29;
    put_u32_le(&mut image, 39, 0xaabb_ccdd);
    image[43..54].copy_from_slice(b"FAT16VOL   ");
    image[54..62].copy_from_slice(b"FAT16   ");
    put_u16_le(&mut image, 510, 0xaa55);

    let fat_start = 512usize;
    put_u16_le(&mut image, fat_start, 0xfff8);
    put_u16_le(&mut image, fat_start + 2, 0xffff);
    put_u16_le(&mut image, fat_start + 4, 0xffff); // cluster 2 end-of-chain

    let root = (1 + 17) * 512;
    let mut entry = [0u8; 32];
    entry[0..11].copy_from_slice(b"ONE     TXT");
    entry[11] = 0x20;
    put_u16_le(&mut entry, 26, 2);
    put_u32_le(&mut entry, 28, 5);
    image[root..root + 32].copy_from_slice(&entry);
    image
}

#[test]
fn fat16_layout_is_classified_and_root_parsed() {
    let image = build_fat16_image();
    let value = parse_fat(&image).unwrap();
    assert_eq!(value["boot_sector"]["fat_type"], "FAT16");
    assert_eq!(value["boot_sector"]["cluster_count"], 4085);
    assert_eq!(value["fat"]["clusters"], 4085);
    assert_eq!(value["fat"]["used"], 1);
    assert_eq!(value["fat"]["eof"], 1);
    assert_eq!(value["fat"]["free"], 4084);
    assert_eq!(value["root_directory"]["entry_count"], 1);
    assert_eq!(value["root_directory"]["entries"][0]["name"], "ONE.TXT");
}

fn build_fat32_image() -> Vec<u8> {
    let mut image = vec![0u8; 24 * 512];
    image[0] = 0xeb;
    image[1] = 0x58;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"MSWIN4.1");
    put_u16_le(&mut image, 11, 512);
    image[13] = 1;
    put_u16_le(&mut image, 14, 1);
    image[16] = 1;
    put_u16_le(&mut image, 17, 0);
    put_u16_le(&mut image, 19, 0);
    image[21] = 0xf8;
    put_u16_le(&mut image, 22, 0);
    put_u16_le(&mut image, 24, 63);
    put_u16_le(&mut image, 26, 255);
    put_u32_le(&mut image, 28, 0);
    put_u32_le(&mut image, 32, 24);
    put_u32_le(&mut image, 36, 1);
    put_u16_le(&mut image, 40, 0);
    put_u16_le(&mut image, 42, 0);
    put_u32_le(&mut image, 44, 2);
    put_u16_le(&mut image, 48, 1);
    put_u16_le(&mut image, 50, 0);
    image[64] = 0x80;
    image[66] = 0x29;
    put_u32_le(&mut image, 67, 0x0102_0304);
    image[71..82].copy_from_slice(b"FAT32VOL   ");
    image[82..90].copy_from_slice(b"FAT32   ");
    put_u16_le(&mut image, 510, 0xaa55);

    let fat = 512usize;
    put_u32_le(&mut image, fat, 0x0fff_fff8);
    put_u32_le(&mut image, fat + 4, 0x0fff_ffff);
    put_u32_le(&mut image, fat + 8, 3); // cluster 2 -> cluster 3
    put_u32_le(&mut image, fat + 12, 0x0fff_ffff); // cluster 3 EOF
    put_u32_le(&mut image, fat + 16, 0); // cluster 4 free
    put_u32_le(&mut image, fat + 20, 0); // cluster 5 free

    let data_start = 2 * 512;
    for index in 0..16usize {
        let mut entry = [0u8; 32];
        if index == 0 {
            entry[0..11].copy_from_slice(b"HELLO   TXT");
            put_u16_le(&mut entry, 26, 4);
            put_u32_le(&mut entry, 28, 10);
        } else {
            let name = format!("F{index:02}     TXT");
            entry[0..11].copy_from_slice(name.as_bytes());
            put_u32_le(&mut entry, 28, index as u32);
        }
        entry[11] = 0x20;
        let offset = data_start + index * 32;
        image[offset..offset + 32].copy_from_slice(&entry);
    }
    let second_cluster = data_start + 512;
    let mut world = [0u8; 32];
    world[0..11].copy_from_slice(b"WORLD   TXT");
    world[11] = 0x20;
    put_u16_le(&mut world, 26, 5);
    put_u32_le(&mut world, 28, 20);
    image[second_cluster..second_cluster + 32].copy_from_slice(&world);
    image
}

#[test]
fn fat32_root_cluster_chain_and_boot_fields() {
    let image = build_fat32_image();
    assert!(is_fat_boot(&image, "disk.img"));
    let value = parse_fat(&image).unwrap();
    assert_eq!(value["boot_sector"]["fat_type"], "FAT32");
    assert_eq!(value["boot_sector"]["root_cluster"], 2);
    assert_eq!(value["boot_sector"]["fs_type_label"], "FAT32");
    assert_eq!(value["fat"]["used"], 2);
    assert_eq!(value["fat"]["eof"], 1);
    assert_eq!(value["fat"]["free"], 20);
    let root = &value["root_directory"];
    assert_eq!(root["mode"], "cluster_chain");
    assert_eq!(root["entry_count"], 17);
    assert_eq!(root["cycle"], false);
    assert_eq!(root["entries"][0]["name"], "HELLO.TXT");
    assert_eq!(root["entries"][0]["first_cluster"], 4);
    assert_eq!(root["entries"][0]["size"], 10);
    assert_eq!(root["entries"][16]["name"], "WORLD.TXT");
    assert_eq!(root["entries"][16]["first_cluster"], 5);
}

#[test]
fn fat_malformed_boot_sector_is_rejected() {
    assert!(parse_fat(&vec![0u8; 512]).is_err());
    let mut image = build_fat12_image();
    image[510] = 0;
    assert!(parse_fat(&image).is_err());
    assert!(!is_fat_boot(&vec![0u8; 4096], "disk.bin"));
}

fn unix_to_filetime(unix_seconds: u64) -> u64 {
    (unix_seconds + 11_644_473_600) * 10_000_000
}

fn write_ntfs_attribute(buffer: &mut Vec<u8>, attr_type: u32, id: u16, value: &[u8]) {
    let mut attr = vec![0u8; 24];
    put_u32_le(&mut attr, 0, attr_type);
    attr[8] = 0;
    attr[9] = 0;
    put_u16_le(&mut attr, 10, 0);
    put_u16_le(&mut attr, 12, 0);
    put_u16_le(&mut attr, 14, id);
    put_u32_le(&mut attr, 16, value.len() as u32);
    put_u16_le(&mut attr, 20, 24);
    attr[22] = 0;
    attr[23] = 0;
    attr.extend_from_slice(value);
    while !attr.len().is_multiple_of(8) {
        attr.push(0);
    }
    let attr_len = attr.len() as u32;
    put_u32_le(&mut attr, 4, attr_len);
    buffer.extend_from_slice(&attr);
}

fn build_ntfs_record(
    record_number: u32,
    sequence: u16,
    directory: bool,
    name: &str,
    data: Option<&[u8]>,
    modified_unix: u64,
) -> Vec<u8> {
    let mut record = vec![0u8; 1024];
    record[0..4].copy_from_slice(b"FILE");
    put_u16_le(&mut record, 4, 0x30); // update sequence offset
    put_u16_le(&mut record, 6, 3); // one USN + two sector fixups
    put_u64_le(&mut record, 8, 100 + u64::from(record_number));
    put_u16_le(&mut record, 16, sequence);
    put_u16_le(&mut record, 18, 1);
    put_u16_le(&mut record, 20, 0x38); // first attribute
    put_u16_le(&mut record, 22, if directory { 0x0003 } else { 0x0001 });
    put_u64_le(&mut record, 32, 0);
    put_u16_le(&mut record, 40, 3);
    put_u32_le(&mut record, 44, record_number);

    let mut attributes = Vec::new();
    let filetime = unix_to_filetime(modified_unix);
    let mut standard = vec![0u8; 48];
    put_u64_le(
        &mut standard,
        0,
        unix_to_filetime(modified_unix.saturating_sub(100)),
    );
    put_u64_le(&mut standard, 8, filetime);
    put_u64_le(&mut standard, 16, filetime);
    put_u64_le(&mut standard, 24, filetime);
    put_u32_le(&mut standard, 32, 0x20);
    write_ntfs_attribute(&mut attributes, 0x10, 0, &standard);

    let name_units: Vec<u16> = name.encode_utf16().collect();
    let mut file_name = vec![0u8; 66 + name_units.len() * 2];
    let parent_reference = (5u64 << 48) | 5u64;
    put_u64_le(&mut file_name, 0, parent_reference);
    put_u64_le(
        &mut file_name,
        8,
        unix_to_filetime(modified_unix.saturating_sub(100)),
    );
    put_u64_le(&mut file_name, 16, filetime);
    put_u64_le(&mut file_name, 24, filetime);
    put_u64_le(&mut file_name, 32, filetime);
    put_u64_le(&mut file_name, 40, 4096);
    put_u64_le(&mut file_name, 48, data.map_or(0, |data| data.len() as u64));
    put_u32_le(
        &mut file_name,
        56,
        if directory { 0x1000_0000 } else { 0x20 },
    );
    file_name[64] = name_units.len() as u8;
    file_name[65] = 1; // Win32 namespace
    for (index, unit) in name_units.iter().enumerate() {
        file_name[66 + index * 2..68 + index * 2].copy_from_slice(&unit.to_le_bytes());
    }
    write_ntfs_attribute(&mut attributes, 0x30, 1, &file_name);
    if let Some(data) = data {
        write_ntfs_attribute(&mut attributes, 0x80, 2, data);
    }
    attributes.extend_from_slice(&0xffff_ffffu32.to_le_bytes());

    let attr_offset = 0x38;
    record[attr_offset..attr_offset + attributes.len()].copy_from_slice(&attributes);
    let used_size = (attr_offset + attributes.len()).div_ceil(8) * 8;
    put_u32_le(&mut record, 24, used_size as u32);
    put_u32_le(&mut record, 28, 1024);

    // Update sequence array: USN=1, replacements are the original zero tails.
    put_u16_le(&mut record, 0x30, 1);
    put_u16_le(&mut record, 0x32, 0);
    put_u16_le(&mut record, 0x34, 0);
    put_u16_le(&mut record, 510, 1);
    put_u16_le(&mut record, 1022, 1);
    record
}

fn build_ntfs_image() -> Vec<u8> {
    let mut boot = vec![0u8; 512];
    boot[0] = 0xeb;
    boot[1] = 0x52;
    boot[2] = 0x90;
    boot[3..11].copy_from_slice(b"NTFS    ");
    put_u16_le(&mut boot, 11, 512);
    boot[13] = 1;
    put_u16_le(&mut boot, 14, 0);
    boot[21] = 0xf8;
    put_u16_le(&mut boot, 24, 63);
    put_u16_le(&mut boot, 26, 255);
    put_u32_le(&mut boot, 28, 0);
    put_u64_le(&mut boot, 40, 100);
    put_u64_le(&mut boot, 48, 4);
    put_u64_le(&mut boot, 56, 8);
    boot[64] = 0xf6; // -10 => 1024-byte file records
    boot[68] = 1;
    put_u64_le(&mut boot, 72, 0x1122_3344_5566_7788);
    put_u32_le(&mut boot, 80, 0);
    put_u16_le(&mut boot, 510, 0xaa55);
    let mft_offset = 4 * 512;
    let mut image = vec![0u8; mft_offset + 3 * 1024];
    image[..512].copy_from_slice(&boot);
    let file_record = build_ntfs_record(0, 7, false, "hello.txt", Some(b"hello"), 1_700_000_000);
    let dir_record = build_ntfs_record(1, 8, true, "folder", None, 1_700_000_100);
    image[mft_offset..mft_offset + 1024].copy_from_slice(&file_record);
    image[mft_offset + 1024..mft_offset + 2048].copy_from_slice(&dir_record);
    image
}

#[test]
fn ntfs_parser_reads_boot_and_mft_records() {
    let image = build_ntfs_image();
    assert!(is_ntfs_boot(&image));
    let value = parse_ntfs(&image).unwrap();
    assert_eq!(value["format"], "ntfs");
    assert_eq!(value["boot_sector"]["bytes_per_sector"], 512);
    assert_eq!(value["boot_sector"]["cluster_size"], 512);
    assert_eq!(value["boot_sector"]["mft_cluster"], 4);
    assert_eq!(value["boot_sector"]["mft_offset"], 2048);
    assert_eq!(value["boot_sector"]["file_record_size"], 1024);
    assert_eq!(value["boot_sector"]["volume_serial"], "1122334455667788");
    let mft = &value["mft"];
    assert_eq!(mft["record_count"], 2);
    assert_eq!(mft["truncated"], false);
    let record = &mft["records"][0];
    assert_eq!(record["name"], "hello.txt");
    assert_eq!(record["directory"], false);
    assert_eq!(record["in_use"], true);
    assert_eq!(record["sequence"], 7);
    assert_eq!(record["size"], 5);
    assert_eq!(
        record["standard_information"]["modified"],
        unix_to_iso(1_700_000_000)
    );
    assert_eq!(record["data_streams"][0]["size"], 5);
    assert_eq!(record["data_streams"][0]["resident"], true);
    assert_eq!(
        record["data_streams"][0]["sha256"],
        hex(&Sha256::digest(b"hello"))
    );
    let dir = &mft["records"][1];
    assert_eq!(dir["name"], "folder");
    assert_eq!(dir["directory"], true);
    assert_eq!(dir["record_number"], 1);
}

#[test]
fn ntfs_fixup_and_boot_validation_reject_corruption() {
    let mut image = build_ntfs_image();
    let mft_offset = 4 * 512;
    image[mft_offset + 510] ^= 0xff;
    assert!(parse_ntfs(&image).is_err());

    let mut bad_oem = build_ntfs_image();
    bad_oem[4] = b'X';
    assert!(parse_ntfs(&bad_oem).is_err());
    assert!(!is_ntfs_boot(&bad_oem));
}

fn write_hfs_plus_fork(
    image: &mut [u8],
    header_offset: usize,
    fork_offset: usize,
    logical_size: u64,
    total_blocks: u32,
    extent: Option<(u32, u32)>,
) {
    put_u64_be(image, header_offset + fork_offset, logical_size);
    put_u32_be(image, header_offset + fork_offset + 8, 0);
    put_u32_be(image, header_offset + fork_offset + 12, total_blocks);
    if let Some((start, count)) = extent {
        put_u32_be(image, header_offset + fork_offset + 16, start);
        put_u32_be(image, header_offset + fork_offset + 20, count);
    }
}

fn build_hfs_plus_image() -> Vec<u8> {
    let block_size = 512u32;
    let total_blocks = 16u32;
    let mut image = vec![0u8; total_blocks as usize * block_size as usize];
    let header = 1024usize;
    put_u16_be(&mut image, header, 0x482b);
    put_u16_be(&mut image, header + 2, 4);
    put_u32_be(&mut image, header + 4, 0x2000); // journaled
    image[header + 8..header + 12].copy_from_slice(b"HFSJ");
    put_u32_be(&mut image, header + 12, 0);
    let epoch = 2_082_844_800u32;
    put_u32_be(&mut image, header + 16, epoch + 1000);
    put_u32_be(&mut image, header + 20, epoch + 2000);
    put_u32_be(&mut image, header + 24, epoch + 3000);
    put_u32_be(&mut image, header + 28, epoch + 4000);
    put_u32_be(&mut image, header + 32, 2);
    put_u32_be(&mut image, header + 36, 3);
    put_u32_be(&mut image, header + 40, block_size);
    put_u32_be(&mut image, header + 44, total_blocks);
    put_u32_be(&mut image, header + 48, 10);
    put_u32_be(&mut image, header + 52, 4);
    put_u32_be(&mut image, header + 64, 20);
    put_u32_be(&mut image, header + 68, 5);
    put_u64_be(&mut image, header + 72, 0x0102_0304_0506_0708);
    for index in 0..8usize {
        put_u32_be(&mut image, header + 80 + index * 4, (index + 1) as u32);
    }
    write_hfs_plus_fork(
        &mut image,
        header,
        112,
        u64::from(total_blocks) * u64::from(block_size),
        total_blocks,
        Some((0, total_blocks)),
    );
    write_hfs_plus_fork(&mut image, header, 192, 0, 0, None);
    write_hfs_plus_fork(&mut image, header, 272, 512, 1, Some((4, 1)));
    write_hfs_plus_fork(&mut image, header, 352, 0, 0, None);
    write_hfs_plus_fork(&mut image, header, 432, 0, 0, None);

    let btree = 4 * 512;
    put_u32_be(&mut image, btree, 0);
    put_u32_be(&mut image, btree + 4, 0);
    image[btree + 8] = 1; // header node
    image[btree + 9] = 0;
    put_u16_be(&mut image, btree + 10, 3);
    let btree_header = btree + 14;
    put_u16_be(&mut image, btree_header, 1);
    put_u32_be(&mut image, btree_header + 2, 1);
    put_u32_be(&mut image, btree_header + 6, 4);
    put_u32_be(&mut image, btree_header + 10, 2);
    put_u32_be(&mut image, btree_header + 14, 5);
    put_u16_be(&mut image, btree_header + 18, 512);
    put_u16_be(&mut image, btree_header + 20, 516);
    put_u32_be(&mut image, btree_header + 22, 1);
    put_u32_be(&mut image, btree_header + 26, 0);
    put_u32_be(&mut image, btree_header + 32, 0);
    image[btree_header + 36] = 0;
    image[btree_header + 37] = 0;
    put_u32_be(&mut image, btree_header + 38, 2);
    image
}

#[test]
fn hfs_plus_parser_reads_volume_header_forks_and_btree_header() {
    let image = build_hfs_plus_image();
    assert!(is_hfs_volume(&image));
    let value = parse_hfs(&image).unwrap();
    assert_eq!(value["format"], "hfs");
    assert_eq!(value["variant"], "hfs+");
    assert_eq!(value["signature"], "H+");
    assert_eq!(value["block_size"], 512);
    assert_eq!(value["total_blocks"], 16);
    assert_eq!(value["free_blocks"], 10);
    assert_eq!(value["used_blocks"], 6);
    assert_eq!(value["file_count"], 2);
    assert_eq!(value["folder_count"], 3);
    assert_eq!(value["created"], "1970-01-01T00:16:40Z");
    assert_eq!(value["modified"], "1970-01-01T00:33:20Z");
    assert_eq!(value["encodings_bitmap"], 0x0102_0304_0506_0708u64);
    assert_eq!(value["attribute_flags"], serde_json::json!(["journaled"]));
    assert_eq!(value["allocation_file"]["extents"][0]["start_block"], 0);
    assert_eq!(value["allocation_file"]["extents"][0]["block_count"], 16);
    let btree = &value["catalog_file"]["btree_header"];
    assert_eq!(btree["node_size"], 512);
    assert_eq!(btree["total_nodes"], 1);
    assert_eq!(btree["leaf_records"], 4);
    assert_eq!(btree["tree_depth"], 1);
    assert_eq!(btree["attributes"], 2);
}

fn build_hfs_classic_image() -> Vec<u8> {
    let mut image = vec![0u8; 4096];
    let mdb = 1024usize;
    put_u16_be(&mut image, mdb, 0x4244);
    let epoch = 2_082_844_800u32;
    put_u32_be(&mut image, mdb + 2, epoch + 1000);
    put_u32_be(&mut image, mdb + 6, epoch + 2000);
    put_u16_be(&mut image, mdb + 10, 0);
    put_u16_be(&mut image, mdb + 18, 8);
    put_u32_be(&mut image, mdb + 20, 512);
    put_u32_be(&mut image, mdb + 24, 512);
    put_u16_be(&mut image, mdb + 28, 3);
    put_u32_be(&mut image, mdb + 30, 16);
    put_u16_be(&mut image, mdb + 34, 4);
    image[mdb + 36] = 4;
    image[mdb + 37..mdb + 41].copy_from_slice(b"Test");
    put_u32_be(&mut image, mdb + 64, epoch + 3000);
    put_u32_be(&mut image, mdb + 84, 2);
    put_u32_be(&mut image, mdb + 88, 1);
    put_u32_be(&mut image, mdb + 130, 512);
    put_u16_be(&mut image, mdb + 134, 4);
    put_u16_be(&mut image, mdb + 136, 1);
    put_u32_be(&mut image, mdb + 146, 512);
    put_u16_be(&mut image, mdb + 150, 5);
    put_u16_be(&mut image, mdb + 152, 1);
    image
}

#[test]
fn hfs_classic_parser_reads_mdb_and_extents() {
    let image = build_hfs_classic_image();
    assert!(is_hfs_volume(&image));
    let value = parse_hfs(&image).unwrap();
    assert_eq!(value["format"], "hfs");
    assert_eq!(value["variant"], "hfs");
    assert_eq!(value["signature"], "BD");
    assert_eq!(value["volume_name"], "Test");
    assert_eq!(value["allocation_block_size"], 512);
    assert_eq!(value["allocation_block_count"], 8);
    assert_eq!(value["free_blocks"], 4);
    assert_eq!(value["used_blocks"], 4);
    assert_eq!(value["file_count"], 2);
    assert_eq!(value["folder_count"], 1);
    assert_eq!(
        value["extents_overflow_file"]["extents"][0]["start_block"],
        4
    );
    assert_eq!(value["catalog_file"]["extents"][0]["start_block"], 5);
}

#[test]
fn hfs_invalid_headers_are_rejected_without_false_detection() {
    assert!(parse_hfs(&vec![0u8; 2048]).is_err());
    let mut bogus = vec![0u8; 2048];
    put_u16_be(&mut bogus, 1024, 0x482b);
    put_u16_be(&mut bogus, 1026, 4);
    // Everything else stays zero: block size/total blocks are invalid.
    assert!(parse_hfs(&bogus).is_err());
    assert!(!is_hfs_volume(&bogus));
}

#[test]
fn filesystem_parsers_survive_generic_malformed_corpus() {
    let fat12 = build_fat12_image();
    let fields = [
        FieldSpec::le("bytes_per_sector", 11, 2),
        FieldSpec::le("sectors_per_cluster", 13, 1),
        FieldSpec::le("reserved_sectors", 14, 2),
        FieldSpec::le("fat_count", 16, 1),
        FieldSpec::le("root_entries", 17, 2),
        FieldSpec::le("total_sectors_16", 19, 2),
        FieldSpec::le("fat_size_16", 22, 2),
        FieldSpec::le("total_sectors_32", 32, 4),
    ];
    malicious::audit_parser("fat12", &fat12, &fields, parse_fat);

    let fat32 = build_fat32_image();
    let fields = [
        FieldSpec::le("bytes_per_sector", 11, 2),
        FieldSpec::le("sectors_per_cluster", 13, 1),
        FieldSpec::le("reserved_sectors", 14, 2),
        FieldSpec::le("fat_count", 16, 1),
        FieldSpec::le("total_sectors_32", 32, 4),
        FieldSpec::le("fat_size_32", 36, 4),
        FieldSpec::le("root_cluster", 44, 4),
    ];
    malicious::audit_parser("fat32", &fat32, &fields, parse_fat);

    let ntfs = build_ntfs_image();
    let fields = [
        FieldSpec::le("bytes_per_sector", 11, 2),
        FieldSpec::le("sectors_per_cluster", 13, 1),
        FieldSpec::le("total_sectors", 40, 8),
        FieldSpec::le("mft_cluster", 48, 8),
        FieldSpec::le("mftmirr_cluster", 56, 8),
        FieldSpec::le("clusters_per_file_record", 64, 1),
    ];
    malicious::audit_parser("ntfs", &ntfs, &fields, parse_ntfs);

    let hfs_plus = build_hfs_plus_image();
    let fields = [
        FieldSpec::be("journal_info_block", 1024 + 12, 4),
        FieldSpec::be("block_size", 1024 + 40, 4),
        FieldSpec::be("total_blocks", 1024 + 44, 4),
        FieldSpec::be("free_blocks", 1024 + 48, 4),
        FieldSpec::be("allocation_fork_logical_size", 1024 + 112, 8),
        FieldSpec::be("catalog_fork_logical_size", 1024 + 272, 8),
        FieldSpec::be("catalog_fork_extent_start", 1024 + 272 + 16, 4),
        FieldSpec::be("catalog_fork_extent_count", 1024 + 272 + 20, 4),
    ];
    malicious::audit_parser("hfs-plus", &hfs_plus, &fields, parse_hfs);

    let hfs_classic = build_hfs_classic_image();
    let fields = [
        FieldSpec::be("allocation_block_count", 1024 + 18, 2),
        FieldSpec::be("allocation_block_size", 1024 + 20, 4),
        FieldSpec::be("allocation_start_block", 1024 + 28, 2),
        FieldSpec::be("free_blocks", 1024 + 34, 2),
        FieldSpec::be("name_length", 1024 + 36, 1),
        FieldSpec::be("catalog_extent_start", 1024 + 150, 2),
        FieldSpec::be("catalog_extent_count", 1024 + 152, 2),
    ];
    malicious::audit_parser("hfs-classic", &hfs_classic, &fields, parse_hfs);
}

#[test]
fn filesystem_malformed_structures_cycles_and_fixups_are_handled() {
    let fat12 = build_fat12_image();
    let mut cases = MalformedCorpus::new();
    cases.add_corrupt_byte(
        MalformedKind::TruncatedHeader,
        "short fat boot sector",
        &fat12[..fat12.len().min(511)],
        510,
        0x00,
    );
    cases.add_field_values(
        &fat12,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("bytes_per_sector", 11, 2),
        &[0, 256, 513, 65535],
    );
    cases.add_field_values(
        &fat12,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("sectors_per_cluster", 13, 1),
        &[0, 3, 255],
    );
    cases.add_field_values(
        &fat12,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("reserved_sectors", 14, 2),
        &[0],
    );
    cases.add_field_values(
        &fat12,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("fat_count", 16, 1),
        &[0, 5],
    );
    cases.add_field_values(
        &fat12,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("media", 21, 1),
        &[0, 0x0f],
    );
    cases.add_field_values(
        &fat12,
        MalformedKind::OversizedLength,
        FieldSpec::le("fat_size_16", 22, 2),
        &[0, 0xffff],
    );
    cases.add_field_values(
        &fat12,
        MalformedKind::OversizedLength,
        FieldSpec::le("total_sectors_16", 19, 2),
        &[1, 0],
    );
    malicious::assert_rejected("fat", &cases.cases, parse_fat);

    // A corrupted or duplicated LFN sequence falls back to the short name
    // instead of trusting a malformed chain.
    let mut bad_lfn_checksum = fat12.clone();
    bad_lfn_checksum[1024 + 13] ^= 0x5a;
    let value = parse_fat(&bad_lfn_checksum).unwrap();
    assert_eq!(
        value["root_directory"]["entries"][0]["name"],
        "LONGFI~1.TXT"
    );
    let mut duplicate_lfn_sequence = fat12.clone();
    duplicate_lfn_sequence[1024] = 0x42;
    let value = parse_fat(&duplicate_lfn_sequence).unwrap();
    assert_eq!(
        value["root_directory"]["entries"][0]["name"],
        "LONGFI~1.TXT"
    );

    // FAT32 root directory cluster loop is detected and bounded.
    let mut fat32 = build_fat32_image();
    put_u32_le(&mut fat32, 512 + 12, 2); // cluster 3 -> cluster 2
    let second_cluster = 2 * 512 + 512;
    for entry in 1..16usize {
        fat32[second_cluster + entry * 32] = 0xe5; // deleted entries: no end marker
    }
    let value = parse_fat(&fat32).unwrap();
    assert_eq!(value["root_directory"]["cycle"], true);
    assert!(value["root_directory"]["entries"].is_array());

    // NTFS fixups use the BPB sector size. A 1024-byte record with two
    // sectors needs two USA entries; keep the MFT at the same file offset
    // while switching to 1024-byte sectors so the fixup stride is observed.
    let ntfs = build_ntfs_image();
    let mft_offset = 4 * 512;
    let mut one_k_sector_ntfs = ntfs.clone();
    put_u16_le(&mut one_k_sector_ntfs, 11, 1024);
    put_u64_le(&mut one_k_sector_ntfs, 48, 2);
    put_u16_le(&mut one_k_sector_ntfs, mft_offset + 6, 2);
    put_u16_le(&mut one_k_sector_ntfs, mft_offset + 1024 + 6, 2);
    let value = parse_ntfs(&one_k_sector_ntfs).unwrap();
    assert_eq!(value["mft"]["record_count"], 2);
    let mut mismatched_fixup = one_k_sector_ntfs;
    put_u16_le(&mut mismatched_fixup, mft_offset + 6, 3);
    assert!(parse_ntfs(&mismatched_fixup).is_err());

    let ntfs = build_ntfs_image();
    let mut cases = MalformedCorpus::new();
    cases.add_field_values(
        &ntfs,
        MalformedKind::CorruptedOffset,
        FieldSpec::le("mft_cluster", 48, 8),
        &[u64::MAX, 10_000],
    );
    cases.add_field_values(
        &ntfs,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("clusters_per_file_record", 64, 1),
        &[0, 1, 0x80],
    );
    cases.add_corrupt_byte(
        MalformedKind::BadChecksum,
        "ntfs update sequence tail corrupted",
        &ntfs,
        mft_offset + 510,
        0xff,
    );
    malicious::assert_rejected("ntfs", &cases.cases, parse_ntfs);

    let hfs_plus = build_hfs_plus_image();
    let mut cases = MalformedCorpus::new();
    cases.add_field_values(
        &hfs_plus,
        MalformedKind::IntegerBoundary,
        FieldSpec::be("block_size", 1024 + 40, 4),
        &[0, 513, 2 * 1024 * 1024],
    );
    cases.add_field_values(
        &hfs_plus,
        MalformedKind::OversizedLength,
        FieldSpec::be("total_blocks", 1024 + 44, 4),
        &[0],
    );
    cases.add_field_values(
        &hfs_plus,
        MalformedKind::OversizedLength,
        FieldSpec::be("free_blocks", 1024 + 48, 4),
        &[17, u32::MAX as u64],
    );
    cases.add_field_values(
        &hfs_plus,
        MalformedKind::OversizedLength,
        FieldSpec::be("allocation_fork_logical_size", 1024 + 112, 8),
        &[1u64 << 40],
    );
    cases.add_field_values(
        &hfs_plus,
        MalformedKind::CorruptedOffset,
        FieldSpec::be("catalog_fork_extent_start", 1024 + 272 + 16, 4),
        &[16, 0xffff_ffff],
    );
    cases.add_field_values(
        &hfs_plus,
        MalformedKind::OversizedLength,
        FieldSpec::be("catalog_fork_extent_count", 1024 + 272 + 20, 4),
        &[17, 0xffff_ffff],
    );
    malicious::assert_rejected("hfs+", &cases.cases, parse_hfs);

    let mut bad_btree = hfs_plus.clone();
    put_u16_be(&mut bad_btree, 4 * 512 + 14 + 18, 100); // invalid node size
    let value = parse_hfs(&bad_btree).unwrap();
    assert!(value["catalog_file"].get("btree_header").is_none());

    let hfs_classic = build_hfs_classic_image();
    let mut cases = MalformedCorpus::new();
    cases.add_field_values(
        &hfs_classic,
        MalformedKind::IntegerBoundary,
        FieldSpec::be("allocation_block_count", 1024 + 18, 2),
        &[0],
    );
    cases.add_field_values(
        &hfs_classic,
        MalformedKind::IntegerBoundary,
        FieldSpec::be("allocation_block_size", 1024 + 20, 4),
        &[0, 511, 513, 2 * 1024 * 1024],
    );
    cases.add_field_values(
        &hfs_classic,
        MalformedKind::OversizedLength,
        FieldSpec::be("free_blocks", 1024 + 34, 2),
        &[9, u16::MAX as u64],
    );
    cases.add_field_values(
        &hfs_classic,
        MalformedKind::IntegerBoundary,
        FieldSpec::be("name_length", 1024 + 36, 1),
        &[0, 28, 255],
    );
    cases.add_field_values(
        &hfs_classic,
        MalformedKind::CorruptedOffset,
        FieldSpec::be("catalog_extent_start", 1024 + 150, 2),
        &[8, u16::MAX as u64],
    );
    cases.add_field_values(
        &hfs_classic,
        MalformedKind::OversizedLength,
        FieldSpec::be("catalog_extent_count", 1024 + 152, 2),
        &[9, u16::MAX as u64],
    );
    cases.add(
        MalformedKind::TruncatedHeader,
        "hfs mdb truncated",
        vec![0u8; 1185],
    );
    malicious::assert_rejected("hfs", &cases.cases, parse_hfs);
}

fn ntfs_file_name_value(
    name: &str,
    parent_record: u64,
    directory: bool,
    real_size: u64,
    modified_unix: u64,
) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut value = vec![0u8; 66 + units.len() * 2];
    let parent_reference = (1u64 << 48) | (parent_record & 0x0000_ffff_ffff_ffff);
    put_u64_le(&mut value, 0, parent_reference);
    let filetime = unix_to_filetime(modified_unix);
    put_u64_le(
        &mut value,
        8,
        unix_to_filetime(modified_unix.saturating_sub(100)),
    );
    put_u64_le(&mut value, 16, filetime);
    put_u64_le(&mut value, 24, filetime);
    put_u64_le(&mut value, 32, filetime);
    put_u64_le(&mut value, 40, 4096);
    put_u64_le(&mut value, 48, real_size);
    put_u32_le(&mut value, 56, if directory { 0x1000_0000 } else { 0x20 });
    value[64] = units.len() as u8;
    value[65] = 1; // Win32 namespace
    for (index, unit) in units.iter().enumerate() {
        value[66 + index * 2..68 + index * 2].copy_from_slice(&unit.to_le_bytes());
    }
    value
}

fn ntfs_standard_info_value(modified_unix: u64) -> Vec<u8> {
    let mut standard = vec![0u8; 48];
    let modified = unix_to_filetime(modified_unix);
    put_u64_le(
        &mut standard,
        0,
        unix_to_filetime(modified_unix.saturating_sub(100)),
    );
    put_u64_le(&mut standard, 8, modified);
    put_u64_le(&mut standard, 16, modified);
    put_u64_le(&mut standard, 24, modified);
    put_u32_le(&mut standard, 32, 0x20);
    standard
}

fn ntfs_resident_attr(attr_type: u32, id: u16, value: &[u8]) -> Vec<u8> {
    let mut attr = Vec::new();
    write_ntfs_attribute(&mut attr, attr_type, id, value);
    attr
}

#[allow(clippy::too_many_arguments)]
fn ntfs_nonresident_attr(
    attr_type: u32,
    id: u16,
    lowest_vcn: u64,
    highest_vcn: u64,
    real_size: u64,
    allocated_size: u64,
    initialized_size: u64,
    mapping: &[u8],
) -> Vec<u8> {
    let mut attr = vec![0u8; 64];
    put_u32_le(&mut attr, 0, attr_type);
    attr[8] = 1; // non-resident
    attr[9] = 0;
    put_u16_le(&mut attr, 10, 0);
    put_u16_le(&mut attr, 12, 0);
    put_u16_le(&mut attr, 14, id);
    put_u64_le(&mut attr, 16, lowest_vcn);
    put_u64_le(&mut attr, 24, highest_vcn);
    put_u16_le(&mut attr, 32, 64);
    put_u64_le(&mut attr, 40, allocated_size);
    put_u64_le(&mut attr, 48, real_size);
    put_u64_le(&mut attr, 56, initialized_size);
    attr.extend_from_slice(mapping);
    while !attr.len().is_multiple_of(8) {
        attr.push(0);
    }
    let len = attr.len() as u32;
    put_u32_le(&mut attr, 4, len);
    attr
}

fn build_ntfs_record_from_attrs(
    record_number: u32,
    sequence: u16,
    in_use: bool,
    directory: bool,
    base_record: u64,
    attributes: &[Vec<u8>],
) -> Vec<u8> {
    let mut record = vec![0u8; 1024];
    record[0..4].copy_from_slice(b"FILE");
    put_u16_le(&mut record, 4, 0x30);
    put_u16_le(&mut record, 6, 3);
    put_u64_le(&mut record, 8, 100 + u64::from(record_number));
    put_u16_le(&mut record, 16, sequence);
    put_u16_le(&mut record, 18, 1);
    put_u16_le(&mut record, 20, 0x38);
    let flags = u16::from(in_use) | if directory { 0x0002 } else { 0 };
    put_u16_le(&mut record, 22, flags);
    put_u64_le(&mut record, 32, base_record);
    put_u16_le(&mut record, 40, 3);
    put_u32_le(&mut record, 44, record_number);
    let mut attr_bytes = Vec::new();
    for attr in attributes {
        attr_bytes.extend_from_slice(attr);
    }
    attr_bytes.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
    assert!(0x38 + attr_bytes.len() <= 1022);
    record[0x38..0x38 + attr_bytes.len()].copy_from_slice(&attr_bytes);
    let used_size = (0x38 + attr_bytes.len()).div_ceil(8) * 8;
    put_u32_le(&mut record, 24, used_size as u32);
    put_u32_le(&mut record, 28, 1024);
    let usn: u16 = 1;
    let tail0 = [record[510], record[511]];
    let tail1 = [record[1022], record[1023]];
    put_u16_le(&mut record, 0x30, usn);
    record[0x32..0x34].copy_from_slice(&tail0);
    record[0x34..0x36].copy_from_slice(&tail1);
    put_u16_le(&mut record, 510, usn);
    put_u16_le(&mut record, 1022, usn);
    record
}

fn build_ntfs_image_from_records(records: &[Vec<u8>], total_sectors: u64) -> Vec<u8> {
    let mut boot = vec![0u8; 512];
    boot[0] = 0xeb;
    boot[1] = 0x52;
    boot[2] = 0x90;
    boot[3..11].copy_from_slice(b"NTFS    ");
    put_u16_le(&mut boot, 11, 512);
    boot[13] = 1;
    put_u16_le(&mut boot, 14, 0);
    boot[21] = 0xf8;
    put_u16_le(&mut boot, 24, 63);
    put_u16_le(&mut boot, 26, 255);
    put_u32_le(&mut boot, 28, 0);
    put_u64_le(&mut boot, 40, total_sectors);
    put_u64_le(&mut boot, 48, 4);
    put_u64_le(&mut boot, 56, 8);
    boot[64] = 0xf6; // -10 => 1024-byte file records
    boot[68] = 1;
    put_u64_le(&mut boot, 72, 0x1122_3344_5566_7788);
    put_u32_le(&mut boot, 80, 0);
    put_u16_le(&mut boot, 510, 0xaa55);
    let mut image = vec![0u8; total_sectors as usize * 512];
    image[..512].copy_from_slice(&boot);
    let mft_offset = 4 * 512;
    for (index, record) in records.iter().enumerate() {
        let offset = mft_offset + index * 1024;
        image[offset..offset + record.len()].copy_from_slice(record);
    }
    image
}

fn build_ntfs_index_root_value(entries: &[(u64, u16, Vec<u8>)]) -> Vec<u8> {
    let mut entries_bytes = Vec::new();
    for (record_number, sequence, key) in entries {
        let mut entry = vec![0u8; 16];
        let reference = (u64::from(*sequence) << 48) | (record_number & 0x0000_ffff_ffff_ffff);
        put_u64_le(&mut entry, 0, reference);
        put_u16_le(&mut entry, 10, key.len() as u16);
        put_u32_le(&mut entry, 12, 0);
        entry.extend_from_slice(key);
        while !entry.len().is_multiple_of(8) {
            entry.push(0);
        }
        let len = entry.len() as u16;
        put_u16_le(&mut entry, 8, len);
        entries_bytes.extend_from_slice(&entry);
    }
    let mut end_entry = vec![0u8; 16];
    put_u16_le(&mut end_entry, 8, 16);
    put_u32_le(&mut end_entry, 12, 0x02);
    entries_bytes.extend_from_slice(&end_entry);
    let mut root = vec![0u8; 32];
    put_u32_le(&mut root, 0, 0x30);
    put_u32_le(&mut root, 4, 1);
    put_u32_le(&mut root, 8, 4096);
    root[12] = 1;
    put_u32_le(&mut root, 16, 16);
    put_u32_le(&mut root, 20, entries_bytes.len() as u32);
    put_u32_le(&mut root, 24, entries_bytes.len() as u32);
    root.extend_from_slice(&entries_bytes);
    root
}

fn build_ntfs_traversal_image_and_expected() -> (Vec<u8>, Vec<u8>) {
    let mut unused = Vec::new();
    for record_number in 0..5u32 {
        unused.push(build_ntfs_record_from_attrs(
            record_number,
            1,
            false,
            false,
            0,
            &[],
        ));
    }
    let root_index = build_ntfs_index_root_value(&[
        (
            6,
            1,
            ntfs_file_name_value("docs", 5, true, 0, 1_700_000_000),
        ),
        (
            7,
            1,
            ntfs_file_name_value("indexname.txt", 5, false, 1546, 1_700_000_000),
        ),
        (
            25,
            1,
            ntfs_file_name_value("../escape", 5, false, 0, 1_700_000_000),
        ),
    ]);
    let root = build_ntfs_record_from_attrs(
        5,
        1,
        true,
        true,
        0,
        &[ntfs_resident_attr(0x90, 0, &root_index)],
    );
    let docs = build_ntfs_record_from_attrs(
        6,
        1,
        true,
        true,
        0,
        &[
            ntfs_resident_attr(0x10, 0, &ntfs_standard_info_value(1_700_000_000)),
            ntfs_resident_attr(
                0x30,
                1,
                &ntfs_file_name_value("docs", 5, true, 0, 1_700_000_000),
            ),
        ],
    );
    let runlist = [
        0x11, 0x01, 30, // VCN 0: length 1, LCN 0 + 30 = 30
        0x01, 0x02, // VCN 1: sparse length 2
        0x11, 0x01, 0xff, // VCN 3: length 1, LCN 30 - 1 = 29
        0x00,
    ];
    let file7 = build_ntfs_record_from_attrs(
        7,
        1,
        true,
        false,
        0,
        &[
            ntfs_resident_attr(0x10, 0, &ntfs_standard_info_value(1_700_000_000)),
            ntfs_resident_attr(
                0x30,
                1,
                &ntfs_file_name_value("mftname.txt", 5, false, 1546, 1_700_000_000),
            ),
            ntfs_nonresident_attr(0x80, 2, 0, 3, 1546, 1024, 1546, &runlist),
        ],
    );
    let attr_list_entry = {
        let mut entry = vec![0u8; 32];
        put_u32_le(&mut entry, 0, 0x80);
        put_u16_le(&mut entry, 4, 32);
        entry[6] = 0; // unnamed data stream
        entry[7] = 26;
        put_u64_le(&mut entry, 8, 0);
        put_u64_le(&mut entry, 16, (1u64 << 48) | 9);
        put_u16_le(&mut entry, 24, 2);
        entry
    };
    let file8 = build_ntfs_record_from_attrs(
        8,
        1,
        true,
        false,
        0,
        &[
            ntfs_resident_attr(
                0x30,
                1,
                &ntfs_file_name_value("inside.txt", 6, false, 4, 1_700_000_100),
            ),
            ntfs_resident_attr(0x20, 2, &attr_list_entry),
        ],
    );
    let file9 = build_ntfs_record_from_attrs(
        9,
        1,
        true,
        false,
        (1u64 << 48) | 8,
        &[ntfs_nonresident_attr(
            0x80,
            3,
            0,
            0,
            4,
            512,
            4,
            &[0x11, 0x01, 42, 0x00],
        )],
    );
    let mut records = unused;
    records.extend([root, docs, file7, file8, file9]);
    let mut image = build_ntfs_image_from_records(&records, 100);

    let mut cluster30 = vec![0u8; 512];
    for (index, byte) in cluster30.iter_mut().enumerate() {
        *byte = ((index * 5 + 1) % 256) as u8;
    }
    let mut cluster29 = vec![0u8; 512];
    for (index, byte) in cluster29.iter_mut().enumerate() {
        *byte = ((index * 9 + 3) % 256) as u8;
    }
    image[30 * 512..31 * 512].copy_from_slice(&cluster30);
    image[29 * 512..30 * 512].copy_from_slice(&cluster29);
    image[42 * 512..42 * 512 + 4].copy_from_slice(b"ext!");

    let mut expected = Vec::new();
    expected.extend_from_slice(&cluster30);
    expected.resize(expected.len() + 1024, 0u8);
    expected.extend_from_slice(&cluster29[..10]);
    (image, expected)
}

#[test]
fn ntfs_traversal_decodes_runlists_attribute_lists_and_index_entries() {
    let (image, expected) = build_ntfs_traversal_image_and_expected();
    let value = parse_ntfs(&image).unwrap();
    assert_eq!(value["mft"]["record_count"], 10);
    assert_eq!(value["mft"]["truncated"], false);
    let record7 = &value["mft"]["records"][7];
    assert_eq!(record7["data_streams"][0]["resident"], false);
    assert_eq!(record7["data_streams"][0]["run_count"], 3);
    assert_eq!(record7["data_streams"][0]["sparse"], true);
    assert_eq!(record7["data_streams"][0]["runs"][0]["lcn"], 30);
    assert_eq!(record7["data_streams"][0]["runs"][1]["sparse"], true);
    assert_eq!(record7["data_streams"][0]["runs"][2]["lcn"], 29);
    assert_eq!(value["mft"]["records"][5]["index_root"]["entry_count"], 3);

    let traversal = &value["traversal"];
    assert_eq!(traversal["truncated"], false);
    assert_eq!(traversal["unsafe_entries"], 1);
    assert_eq!(traversal["cycles"], 0);
    let entries = traversal["entries"].as_array().unwrap();
    let paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["docs", "docs/inside.txt", "indexname.txt"]);
    assert!(
        !paths
            .iter()
            .any(|path| path.contains("..") || path.starts_with('/'))
    );
    assert!(!paths.contains(&"mftname.txt"));

    let docs = &entries[0];
    assert_eq!(docs["kind"], "directory");
    assert_eq!(docs["directory"], true);
    assert_eq!(docs["record_number"], 6);

    let inside = &entries[1];
    assert_eq!(inside["kind"], "file");
    assert_eq!(inside["size"], 4);
    assert_eq!(inside["payload_sha256"], hex(&Sha256::digest(b"ext!")));
    assert_eq!(inside["payload_hashed_bytes"], 4);
    assert_eq!(inside["payload_complete"], true);
    assert_eq!(inside["preview_hex"], hex(b"ext!"));
    assert_eq!(inside["payload_source"], "non-resident");
    assert_eq!(inside["data_stream"]["runs"][0]["lcn"], 42);
    assert_eq!(inside["record_number"], 8);

    let indexname = &entries[2];
    assert_eq!(indexname["kind"], "file");
    assert_eq!(indexname["record_number"], 7);
    assert_eq!(indexname["size"], 1546);
    assert_eq!(indexname["payload_sha256"], hex(&Sha256::digest(&expected)));
    assert_eq!(indexname["payload_hashed_bytes"], 1546);
    assert_eq!(indexname["payload_complete"], true);
    assert_eq!(indexname["payload_truncated"], false);
    assert_eq!(indexname["preview_hex"], hex(&expected[..16]));
    assert_eq!(indexname["payload_source"], "non-resident-sparse");
    assert_eq!(indexname["data_stream"]["run_count"], 3);
    assert_eq!(indexname["data_stream"]["sparse"], true);
    assert_eq!(indexname["modified"], unix_to_iso(1_700_000_000));
}

fn build_ntfs_single_file_image(
    name: &str,
    real_size: u64,
    mapping: &[u8],
    highest_vcn: u64,
) -> Vec<u8> {
    let record = build_ntfs_record_from_attrs(
        0,
        1,
        true,
        false,
        0,
        &[
            ntfs_resident_attr(
                0x30,
                1,
                &ntfs_file_name_value(name, 5, false, real_size, 1_700_000_000),
            ),
            ntfs_nonresident_attr(0x80, 2, 0, highest_vcn, real_size, 0, real_size, mapping),
        ],
    );
    build_ntfs_image_from_records(&[record], 100)
}

#[test]
fn ntfs_traversal_bounds_sparse_payloads_runlists_and_parent_cycles() {
    // Huge sparse run hits the per-file payload cap without reading disk data.
    let sparse_mapping = [0x02, 0x10, 0x27, 0x00]; // length 10000, sparse
    let huge_size = 10_000u64 * 512;
    let image = build_ntfs_single_file_image("huge.bin", huge_size, &sparse_mapping, 9999);
    let value = parse_ntfs(&image).unwrap();
    let traversal = &value["traversal"];
    assert_eq!(traversal["truncated"], true);
    assert_eq!(
        traversal["payload_bytes_hashed"],
        FS_TRAVERSAL_MAX_PAYLOAD_BYTES_PER_FILE
    );
    let entry = &traversal["entries"][0];
    assert_eq!(entry["path"], "huge.bin");
    assert_eq!(entry["payload_size"], huge_size);
    assert_eq!(
        entry["payload_hashed_bytes"],
        FS_TRAVERSAL_MAX_PAYLOAD_BYTES_PER_FILE
    );
    assert_eq!(entry["payload_complete"], false);
    assert_eq!(entry["payload_truncated"], true);
    assert_eq!(entry["preview_hex"], "0".repeat(32));
    assert_eq!(entry["payload_source"], "non-resident-sparse");

    // Malformed/truncated mapping pairs return a bounded partial result.
    let broken_mapping = [0x14, 0x01, 0x02, 0x00];
    let image = build_ntfs_single_file_image("broken.bin", 100, &broken_mapping, 0);
    let value = parse_ntfs(&image).unwrap();
    assert_eq!(value["traversal"]["truncated"], true);
    let entry = &value["traversal"]["entries"][0];
    assert_eq!(entry["payload_complete"], false);
    assert_eq!(entry["payload_hashed_bytes"], 0);
    assert_eq!(
        value["mft"]["records"][0]["data_streams"][0]["runlist_truncated"],
        true
    );

    // Parent reference cycle between two directory records is detected.
    let record0 = build_ntfs_record_from_attrs(
        0,
        1,
        true,
        true,
        0,
        &[ntfs_resident_attr(
            0x30,
            1,
            &ntfs_file_name_value("A", 1, true, 0, 1_700_000_000),
        )],
    );
    let record1 = build_ntfs_record_from_attrs(
        1,
        1,
        true,
        true,
        0,
        &[ntfs_resident_attr(
            0x30,
            1,
            &ntfs_file_name_value("B", 0, true, 0, 1_700_000_000),
        )],
    );
    let image = build_ntfs_image_from_records(&[record0, record1], 20);
    let value = parse_ntfs(&image).unwrap();
    let traversal = &value["traversal"];
    assert_eq!(traversal["truncated"], true);
    assert!(traversal["cycles"].as_u64().unwrap() >= 2);
    assert_eq!(traversal["entries"].as_array().unwrap().len(), 0);
}

fn build_ntfs_index_root_with_child(
    record_number: u64,
    sequence: u16,
    key: Vec<u8>,
    child_vcn: u64,
) -> Vec<u8> {
    let mut entry = vec![0u8; 16];
    let reference = (u64::from(sequence) << 48) | (record_number & 0x0000_ffff_ffff_ffff);
    put_u64_le(&mut entry, 0, reference);
    put_u16_le(&mut entry, 10, key.len() as u16);
    put_u32_le(&mut entry, 12, 0x01); // has sub-node
    entry.extend_from_slice(&key);
    while !entry.len().is_multiple_of(8) {
        entry.push(0);
    }
    let vcn_offset = entry.len();
    entry.extend_from_slice(&child_vcn.to_le_bytes());
    let len = entry.len() as u16;
    put_u16_le(&mut entry, 8, len);
    let mut entries_bytes = Vec::new();
    entries_bytes.extend_from_slice(&entry);
    let mut end_entry = vec![0u8; 16];
    put_u16_le(&mut end_entry, 8, 16);
    put_u32_le(&mut end_entry, 12, 0x02);
    entries_bytes.extend_from_slice(&end_entry);
    let mut root = vec![0u8; 32];
    put_u32_le(&mut root, 0, 0x30);
    put_u32_le(&mut root, 4, 1);
    put_u32_le(&mut root, 8, 512);
    root[12] = 1;
    put_u32_le(&mut root, 16, 16);
    put_u32_le(&mut root, 20, entries_bytes.len() as u32);
    put_u32_le(&mut root, 24, entries_bytes.len() as u32);
    let _ = vcn_offset;
    root.extend_from_slice(&entries_bytes);
    root
}

fn build_ntfs_index_buffer_value(entries: &[(u64, u16, Vec<u8>)]) -> Vec<u8> {
    let mut buffer = vec![0u8; 512];
    buffer[0..4].copy_from_slice(b"INDX");
    put_u16_le(&mut buffer, 4, 0x28);
    put_u16_le(&mut buffer, 6, 2); // USN + one sector replacement
    put_u64_le(&mut buffer, 8, 1);
    put_u64_le(&mut buffer, 16, 0);
    let entries_offset = 0x18usize;
    let entries_start = 0x18 + entries_offset;
    put_u32_le(&mut buffer, 0x18, entries_offset as u32);
    let mut entries_bytes = Vec::new();
    for (record_number, sequence, key) in entries {
        let mut entry = vec![0u8; 16];
        let reference = (u64::from(*sequence) << 48) | (record_number & 0x0000_ffff_ffff_ffff);
        put_u64_le(&mut entry, 0, reference);
        put_u16_le(&mut entry, 10, key.len() as u16);
        put_u32_le(&mut entry, 12, 0);
        entry.extend_from_slice(key);
        while !entry.len().is_multiple_of(8) {
            entry.push(0);
        }
        let len = entry.len() as u16;
        put_u16_le(&mut entry, 8, len);
        entries_bytes.extend_from_slice(&entry);
    }
    let mut end_entry = vec![0u8; 16];
    put_u16_le(&mut end_entry, 8, 16);
    put_u32_le(&mut end_entry, 12, 0x02);
    entries_bytes.extend_from_slice(&end_entry);
    put_u32_le(&mut buffer, 0x1c, entries_bytes.len() as u32);
    put_u32_le(&mut buffer, 0x20, entries_bytes.len() as u32);
    buffer[entries_start..entries_start + entries_bytes.len()].copy_from_slice(&entries_bytes);
    let usn: u16 = 1;
    let tail = [buffer[510], buffer[511]];
    put_u16_le(&mut buffer, 0x28, usn);
    buffer[0x2a..0x2c].copy_from_slice(&tail);
    put_u16_le(&mut buffer, 510, usn);
    buffer
}

#[test]
fn ntfs_traversal_reads_index_allocation_buffers() {
    let mut records = Vec::new();
    for record_number in 0..5u32 {
        records.push(build_ntfs_record_from_attrs(
            record_number,
            1,
            false,
            false,
            0,
            &[],
        ));
    }
    let root_index = build_ntfs_index_root_with_child(
        7,
        1,
        ntfs_file_name_value("allocated.txt", 5, false, 3, 1_700_000_000),
        0,
    );
    let allocation_mapping = [0x11, 0x01, 30, 0x00];
    records.push(build_ntfs_record_from_attrs(
        5,
        1,
        true,
        true,
        0,
        &[
            ntfs_resident_attr(0x90, 0, &root_index),
            ntfs_nonresident_attr(0xa0, 1, 0, 0, 512, 512, 512, &allocation_mapping),
        ],
    ));
    records.push(build_ntfs_record_from_attrs(6, 1, false, false, 0, &[]));
    records.push(build_ntfs_record_from_attrs(
        7,
        1,
        true,
        false,
        0,
        &[
            ntfs_resident_attr(
                0x30,
                1,
                &ntfs_file_name_value("mft7.txt", 5, false, 3, 1_700_000_000),
            ),
            ntfs_resident_attr(0x80, 2, b"abc"),
        ],
    ));
    records.push(build_ntfs_record_from_attrs(
        8,
        1,
        true,
        false,
        0,
        &[
            ntfs_resident_attr(
                0x30,
                1,
                &ntfs_file_name_value("mft8.txt", 5, false, 3, 1_700_000_001),
            ),
            ntfs_resident_attr(0x80, 2, b"def"),
        ],
    ));
    let mut image = build_ntfs_image_from_records(&records, 40);
    let index_buffer = build_ntfs_index_buffer_value(&[(
        8,
        1,
        ntfs_file_name_value("second.txt", 5, false, 3, 1_700_000_001),
    )]);
    image[30 * 512..30 * 512 + index_buffer.len()].copy_from_slice(&index_buffer);

    let value = parse_ntfs(&image).unwrap();
    assert_eq!(value["mft"]["records"][5]["index_root"]["entry_count"], 1);
    let traversal = &value["traversal"];
    assert_eq!(traversal["truncated"], false);
    assert_eq!(traversal["index_nodes_read"], 1);
    assert_eq!(traversal["index_entries_seen"], 2);
    assert_eq!(traversal["index_cycles"], 0);
    let entries = traversal["entries"].as_array().unwrap();
    let paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["allocated.txt", "second.txt"]);
    assert_eq!(entries[0]["payload_sha256"], hex(&Sha256::digest(b"abc")));
    assert_eq!(entries[1]["payload_sha256"], hex(&Sha256::digest(b"def")));
    assert_eq!(entries[0]["record_number"], 7);
    assert_eq!(entries[1]["record_number"], 8);
}

#[derive(Clone)]
struct TestHfsFork {
    logical_size: u64,
    total_blocks: u32,
    extents: Vec<(u32, u32)>,
}

fn write_test_hfs_fork(
    image: &mut [u8],
    header_offset: usize,
    fork_offset: usize,
    fork: &TestHfsFork,
) {
    put_u64_be(image, header_offset + fork_offset, fork.logical_size);
    put_u32_be(image, header_offset + fork_offset + 8, 0);
    put_u32_be(image, header_offset + fork_offset + 12, fork.total_blocks);
    for (index, (start, count)) in fork.extents.iter().take(8).enumerate() {
        put_u32_be(image, header_offset + fork_offset + 16 + index * 8, *start);
        put_u32_be(image, header_offset + fork_offset + 20 + index * 8, *count);
    }
}

fn write_test_hfs_volume(
    image: &mut [u8],
    block_size: u32,
    total_blocks: u32,
    free_blocks: u32,
    extents_fork: &TestHfsFork,
    catalog_fork: &TestHfsFork,
    attributes_fork: &TestHfsFork,
) {
    let header = 1024usize;
    put_u16_be(image, header, 0x482b);
    put_u16_be(image, header + 2, 4);
    put_u32_be(image, header + 4, 0x2000);
    image[header + 8..header + 12].copy_from_slice(b"HFSJ");
    put_u32_be(image, header + 12, 0);
    let epoch = 2_082_844_800u32;
    put_u32_be(image, header + 16, epoch + 1000);
    put_u32_be(image, header + 20, epoch + 2000);
    put_u32_be(image, header + 24, epoch + 3000);
    put_u32_be(image, header + 28, epoch + 4000);
    put_u32_be(image, header + 32, 3);
    put_u32_be(image, header + 36, 2);
    put_u32_be(image, header + 40, block_size);
    put_u32_be(image, header + 44, total_blocks);
    put_u32_be(image, header + 48, free_blocks);
    put_u32_be(image, header + 52, 10);
    put_u32_be(image, header + 56, 4);
    put_u32_be(image, header + 60, 4);
    put_u32_be(image, header + 64, 30);
    put_u32_be(image, header + 68, 5);
    put_u64_be(image, header + 72, 0x0102_0304_0506_0708);
    for index in 0..8usize {
        put_u32_be(image, header + 80 + index * 4, (index + 1) as u32);
    }
    let allocation = TestHfsFork {
        logical_size: u64::from(total_blocks) * u64::from(block_size),
        total_blocks,
        extents: vec![(0, total_blocks)],
    };
    write_test_hfs_fork(image, header, 112, &allocation);
    write_test_hfs_fork(image, header, 192, extents_fork);
    write_test_hfs_fork(image, header, 272, catalog_fork);
    write_test_hfs_fork(image, header, 352, attributes_fork);
    let empty = TestHfsFork {
        logical_size: 0,
        total_blocks: 0,
        extents: Vec::new(),
    };
    write_test_hfs_fork(image, header, 432, &empty);
}

fn write_test_hfs_btree_header(
    node: &mut [u8],
    node_size: u16,
    total_nodes: u32,
    first_leaf_node: u32,
    last_leaf_node: u32,
    leaf_records: u32,
) {
    node[8] = 1; // header node
    node[9] = 0;
    put_u16_be(node, 10, 3);
    let header = 14usize;
    put_u16_be(node, header, 1); // tree depth
    put_u32_be(node, header + 2, 1); // root node
    put_u32_be(node, header + 6, leaf_records);
    put_u32_be(node, header + 10, first_leaf_node);
    put_u32_be(node, header + 14, last_leaf_node);
    put_u16_be(node, header + 18, node_size);
    put_u16_be(node, header + 20, 516);
    put_u32_be(node, header + 22, total_nodes);
    put_u32_be(node, header + 26, 0);
    put_u32_be(node, header + 32, 4096);
    node[header + 36] = 0;
    node[header + 37] = 0;
    put_u32_be(node, header + 38, 2);
}

fn write_test_hfs_btree_leaf(
    node: &mut [u8],
    node_size: usize,
    records: &[Vec<u8>],
    forward_link: u32,
) {
    node[8] = 0xff; // leaf node (signed -1)
    node[9] = 1;
    put_u16_be(node, 10, records.len() as u16);
    put_u32_be(node, 0, forward_link);
    put_u32_be(node, 4, 0);
    let table_start = node_size - (records.len() + 1) * 2;
    let mut offset = 14usize;
    let mut offsets = Vec::new();
    for record in records {
        offsets.push(offset as u16);
        node[offset..offset + record.len()].copy_from_slice(record);
        offset += record.len();
    }
    offsets.push(offset as u16);
    assert!(offset <= table_start);
    for (index, value) in offsets.iter().enumerate() {
        put_u16_be(node, table_start + index * 2, *value);
    }
}

fn hfs_catalog_key(parent_id: u32, name: &str) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut key = vec![0u8; 2 + 6 + units.len() * 2];
    put_u16_be(&mut key, 0, (6 + units.len() * 2) as u16);
    put_u32_be(&mut key, 2, parent_id);
    put_u16_be(&mut key, 6, units.len() as u16);
    for (index, unit) in units.iter().enumerate() {
        put_u16_be(&mut key, 8 + index * 2, *unit);
    }
    key
}

fn hfs_catalog_folder_record(
    parent_id: u32,
    name: &str,
    id: u32,
    create_unix: u32,
    modify_unix: u32,
) -> Vec<u8> {
    let epoch = 2_082_844_800u32;
    let mut record = hfs_catalog_key(parent_id, name);
    let data = record.len();
    record.resize(data + 84, 0);
    put_u16_be(&mut record, data, 0x0001);
    put_u16_be(&mut record, data + 2, 0);
    put_u32_be(&mut record, data + 4, 0);
    put_u32_be(&mut record, data + 8, id);
    put_u32_be(&mut record, data + 12, epoch + create_unix);
    put_u32_be(&mut record, data + 16, epoch + modify_unix);
    put_u32_be(&mut record, data + 20, epoch + modify_unix);
    put_u32_be(&mut record, data + 24, epoch + modify_unix);
    put_u32_be(&mut record, data + 28, 0);
    put_u32_be(&mut record, data + 32, 501);
    put_u32_be(&mut record, data + 36, 20);
    put_u16_be(&mut record, data + 42, 0o040755);
    put_u32_be(&mut record, data + 80, 4);
    record
}

#[allow(clippy::too_many_arguments)]
fn hfs_catalog_file_record(
    parent_id: u32,
    name: &str,
    id: u32,
    create_unix: u32,
    modify_unix: u32,
    owner_flags: u8,
    data_fork: &TestHfsFork,
    resource_fork: &TestHfsFork,
) -> Vec<u8> {
    let epoch = 2_082_844_800u32;
    let mut record = hfs_catalog_key(parent_id, name);
    let data = record.len();
    record.resize(data + 248, 0);
    put_u16_be(&mut record, data, 0x0002);
    put_u16_be(&mut record, data + 2, 0);
    put_u32_be(&mut record, data + 8, id);
    put_u32_be(&mut record, data + 12, epoch + create_unix);
    put_u32_be(&mut record, data + 16, epoch + modify_unix);
    put_u32_be(&mut record, data + 20, epoch + modify_unix);
    put_u32_be(&mut record, data + 24, epoch + modify_unix);
    put_u32_be(&mut record, data + 28, 0);
    put_u32_be(&mut record, data + 32, 501);
    put_u32_be(&mut record, data + 36, 20);
    record[data + 41] = owner_flags;
    put_u16_be(&mut record, data + 42, 0o100644);
    put_u32_be(&mut record, data + 80, 4);
    let mut fork_bytes = vec![0u8; 80];
    put_u64_be(&mut fork_bytes, 0, data_fork.logical_size);
    put_u32_be(&mut fork_bytes, 12, data_fork.total_blocks);
    for (index, (start, count)) in data_fork.extents.iter().take(8).enumerate() {
        put_u32_be(&mut fork_bytes, 16 + index * 8, *start);
        put_u32_be(&mut fork_bytes, 20 + index * 8, *count);
    }
    record[data + 88..data + 168].copy_from_slice(&fork_bytes);
    let mut resource_bytes = vec![0u8; 80];
    put_u64_be(&mut resource_bytes, 0, resource_fork.logical_size);
    put_u32_be(&mut resource_bytes, 12, resource_fork.total_blocks);
    for (index, (start, count)) in resource_fork.extents.iter().take(8).enumerate() {
        put_u32_be(&mut resource_bytes, 16 + index * 8, *start);
        put_u32_be(&mut resource_bytes, 20 + index * 8, *count);
    }
    record[data + 168..data + 248].copy_from_slice(&resource_bytes);
    record
}

fn hfs_extent_overflow_record(
    fork_type: u8,
    file_id: u32,
    start_block: u32,
    extents: &[(u32, u32)],
) -> Vec<u8> {
    let mut record = vec![0u8; 2 + 10 + 64];
    put_u16_be(&mut record, 0, 10);
    record[2] = fork_type;
    put_u32_be(&mut record, 4, file_id);
    put_u32_be(&mut record, 8, start_block);
    for (index, (start, count)) in extents.iter().take(8).enumerate() {
        put_u32_be(&mut record, 12 + index * 8, *start);
        put_u32_be(&mut record, 16 + index * 8, *count);
    }
    record
}

fn hfs_inline_decmpfs_record(file_id: u32, content: &[u8]) -> Vec<u8> {
    let name = "com.apple.decmpfs";
    let units: Vec<u16> = name.encode_utf16().collect();
    let key_len = 12 + units.len() * 2;
    let mut record = vec![0u8; 2 + key_len];
    put_u16_be(&mut record, 0, key_len as u16);
    put_u32_be(&mut record, 4, file_id);
    put_u32_be(&mut record, 8, 0);
    put_u16_be(&mut record, 12, units.len() as u16);
    for (index, unit) in units.iter().enumerate() {
        put_u16_be(&mut record, 14 + index * 2, *unit);
    }
    let data = record.len();
    record.resize(data + 16 + content.len(), 0);
    put_u32_be(&mut record, data, 0x20);
    put_u32_be(&mut record, data + 12, content.len() as u32);
    record[data + 16..data + 16 + content.len()].copy_from_slice(content);
    record
}

fn decmpfs_header(method: u32, uncompressed_size: u64, compressed: &[u8]) -> Vec<u8> {
    let mut content = vec![0u8; 16];
    put_u32_le(&mut content, 0, 0x636d_7066); // "fpmc"
    put_u32_le(&mut content, 4, method);
    put_u64_le(&mut content, 8, uncompressed_size);
    content.extend_from_slice(compressed);
    content
}

fn hfs_plus_note_payload() -> Vec<u8> {
    (0..700)
        .map(|index| ((index * 13 + 7) % 256) as u8)
        .collect()
}

fn build_hfs_plus_catalog_image() -> Vec<u8> {
    let block_size = 512u32;
    let total_blocks = 48u32;
    let mut image = vec![0u8; total_blocks as usize * block_size as usize];
    let empty_fork = TestHfsFork {
        logical_size: 0,
        total_blocks: 0,
        extents: Vec::new(),
    };
    let extents_fork = TestHfsFork {
        logical_size: 1024,
        total_blocks: 2,
        extents: vec![(12, 2)],
    };
    let catalog_fork = TestHfsFork {
        logical_size: 4096,
        total_blocks: 8,
        extents: vec![(4, 8)],
    };
    let attributes_fork = TestHfsFork {
        logical_size: 1024,
        total_blocks: 2,
        extents: vec![(14, 2)],
    };
    write_test_hfs_volume(
        &mut image,
        block_size,
        total_blocks,
        24,
        &extents_fork,
        &catalog_fork,
        &attributes_fork,
    );

    let note_data = hfs_plus_note_payload();
    image[20 * 512..20 * 512 + 512].copy_from_slice(&note_data[..512]);
    image[22 * 512..22 * 512 + 188].copy_from_slice(&note_data[512..700]);
    let compressed = [0x78u8, 0x9c, 1, 2, 3, 4, 5, 6];
    let resource_bytes = [0x78u8, 0x9c, 0xaa, 0xbb, 0xcc, 0xdd];
    image[24 * 512..24 * 512 + resource_bytes.len()].copy_from_slice(&resource_bytes);

    let catalog_records = vec![
        hfs_catalog_folder_record(1, "Build", 2, 1000, 2000),
        hfs_catalog_folder_record(2, "docs", 16, 1000, 2000),
        hfs_catalog_file_record(
            16,
            "note.txt",
            20,
            1500,
            2000,
            0,
            &TestHfsFork {
                logical_size: 700,
                total_blocks: 2,
                extents: vec![(20, 1)],
            },
            &empty_fork,
        ),
        hfs_catalog_file_record(
            2,
            "comp.bin",
            21,
            1600,
            2001,
            0x20,
            &empty_fork,
            &empty_fork,
        ),
        hfs_catalog_file_record(
            2,
            "res.bin",
            22,
            1700,
            2002,
            0x20,
            &empty_fork,
            &TestHfsFork {
                logical_size: 6,
                total_blocks: 1,
                extents: vec![(24, 1)],
            },
        ),
        hfs_catalog_file_record(2, "../escape", 23, 1800, 2003, 0, &empty_fork, &empty_fork),
    ];
    let header_node = 4 * 512usize;
    write_test_hfs_btree_header(
        &mut image[header_node..header_node + 2048],
        2048,
        2,
        1,
        1,
        catalog_records.len() as u32,
    );
    let leaf_node = 8 * 512usize;
    write_test_hfs_btree_leaf(
        &mut image[leaf_node..leaf_node + 2048],
        2048,
        &catalog_records,
        0,
    );

    let overflow_header = 12 * 512usize;
    write_test_hfs_btree_header(
        &mut image[overflow_header..overflow_header + 512],
        512,
        2,
        1,
        1,
        1,
    );
    let overflow_leaf = 13 * 512usize;
    let overflow_record = hfs_extent_overflow_record(0x00, 20, 1, &[(22, 1)]);
    write_test_hfs_btree_leaf(
        &mut image[overflow_leaf..overflow_leaf + 512],
        512,
        &[overflow_record],
        0,
    );

    let attr_header = 14 * 512usize;
    write_test_hfs_btree_header(&mut image[attr_header..attr_header + 512], 512, 2, 1, 1, 2);
    let attr_leaf = 15 * 512usize;
    let comp_content = decmpfs_header(3, 100, &compressed);
    let res_content = decmpfs_header(4, 555, &[]);
    let attr_records = vec![
        hfs_inline_decmpfs_record(21, &comp_content),
        hfs_inline_decmpfs_record(22, &res_content),
    ];
    write_test_hfs_btree_leaf(
        &mut image[attr_leaf..attr_leaf + 512],
        512,
        &attr_records,
        0,
    );
    image
}

#[test]
fn hfs_plus_traversal_reads_catalog_forks_overflow_and_decmpfs() {
    let image = build_hfs_plus_catalog_image();
    let value = parse_hfs(&image).unwrap();
    assert_eq!(value["variant"], "hfs+");
    assert_eq!(value["block_size"], 512);
    assert_eq!(value["total_blocks"], 48);
    assert_eq!(value["catalog_file"]["btree_header"]["node_size"], 2048);

    let traversal = &value["traversal"];
    assert_eq!(traversal["truncated"], false);
    assert_eq!(traversal["cycles"], 0);
    assert_eq!(traversal["unsafe_entries"], 1);
    assert_eq!(traversal["catalog_nodes_visited"], 1);
    assert_eq!(traversal["catalog_records_visited"], 6);
    assert_eq!(traversal["catalog_truncated"], false);
    assert_eq!(traversal["extents_overflow"]["entries"], 1);
    assert_eq!(traversal["extents_overflow"]["truncated"], false);
    assert_eq!(traversal["decmpfs_attributes"]["entries"], 2);
    assert_eq!(value["truncated"], false);

    let entries = traversal["entries"].as_array().unwrap();
    let paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["comp.bin", "docs", "docs/note.txt", "res.bin"]);
    assert!(
        !paths
            .iter()
            .any(|path| path.contains("..") || path.starts_with('/'))
    );

    let comp = &entries[0];
    let compressed = [0x78u8, 0x9c, 1, 2, 3, 4, 5, 6];
    assert_eq!(comp["kind"], "file");
    assert_eq!(comp["size"], 0);
    assert_eq!(comp["compression"]["detected"], true);
    assert_eq!(comp["compression"]["method_code"], 3);
    assert_eq!(comp["compression"]["method"], "zlib-inline");
    assert_eq!(comp["compression"]["source"], "decmpfs-inline");
    assert_eq!(comp["compression"]["decoded"], false);
    assert_eq!(comp["compression"]["header_valid"], true);
    assert_eq!(comp["compression"]["uncompressed_size"], 100);
    assert_eq!(comp["compression"]["stored_size"], 8);
    assert_eq!(
        comp["compression"]["stored_sha256"],
        hex(&Sha256::digest(compressed))
    );
    assert_eq!(comp["payload_source"], "decmpfs-inline");
    assert_eq!(comp["payload_decoded"], false);
    assert_eq!(comp["payload_sha256"], hex(&Sha256::digest(compressed)));
    assert_eq!(comp["payload_hashed_bytes"], 8);
    assert_eq!(comp["payload_complete"], true);
    assert_eq!(comp["preview_hex"], hex(&compressed));
    assert_eq!(comp["data_fork"]["logical_size"], 0);

    let docs = &entries[1];
    assert_eq!(docs["kind"], "directory");
    assert_eq!(docs["directory"], true);
    assert_eq!(docs["catalog_id"], 16);
    assert_eq!(docs["created"], unix_to_iso(1000));
    assert_eq!(docs["file_mode"], 0o040755);

    let note = &entries[2];
    let note_data = hfs_plus_note_payload();
    assert_eq!(note["kind"], "file");
    assert_eq!(note["size"], 700);
    assert_eq!(note["created"], unix_to_iso(1500));
    assert_eq!(note["modified"], unix_to_iso(2000));
    assert_eq!(note["owner_id"], 501);
    assert_eq!(note["group_id"], 20);
    assert_eq!(note["file_mode"], 0o100644);
    assert_eq!(note["payload_sha256"], hex(&Sha256::digest(&note_data)));
    assert_eq!(note["payload_hashed_bytes"], 700);
    assert_eq!(note["payload_complete"], true);
    assert_eq!(note["preview_hex"], hex(&note_data[..16]));
    assert_eq!(note["payload_source"], "data-fork");
    assert_eq!(note["compression"], serde_json::Value::Null);
    assert_eq!(note["data_fork"]["logical_size"], 700);
    assert_eq!(note["data_fork"]["total_blocks"], 2);
    let extents = note["data_fork"]["extents"].as_array().unwrap();
    assert_eq!(extents.len(), 2);
    assert_eq!(extents[0]["start_block"], 20);
    assert_eq!(extents[0]["block_count"], 1);
    assert_eq!(extents[1]["start_block"], 22);
    assert_eq!(extents[1]["block_count"], 1);
    assert_eq!(note["data_fork"]["extents_truncated"], false);
    assert_eq!(
        note["data_fork"]["payload_sha256"],
        hex(&Sha256::digest(&note_data))
    );

    let res = &entries[3];
    let resource_bytes = [0x78u8, 0x9c, 0xaa, 0xbb, 0xcc, 0xdd];
    assert_eq!(res["kind"], "file");
    assert_eq!(res["compression"]["detected"], true);
    assert_eq!(res["compression"]["method_code"], 4);
    assert_eq!(res["compression"]["method"], "zlib-resource");
    assert_eq!(res["compression"]["source"], "resource-fork");
    assert_eq!(res["compression"]["decoded"], false);
    assert_eq!(res["compression"]["uncompressed_size"], 555);
    assert_eq!(res["compression"]["stored_size"], 6);
    assert_eq!(
        res["compression"]["stored_sha256"],
        hex(&Sha256::digest(resource_bytes))
    );
    assert_eq!(res["payload_source"], "resource-fork");
    assert_eq!(res["payload_sha256"], hex(&Sha256::digest(resource_bytes)));
    assert_eq!(res["payload_hashed_bytes"], 6);
    assert_eq!(res["payload_complete"], true);
    assert_eq!(res["resource_fork"]["logical_size"], 6);
    assert_eq!(res["resource_fork"]["total_blocks"], 1);
    assert_eq!(
        res["resource_fork"]["payload_sha256"],
        hex(&Sha256::digest(resource_bytes))
    );
}

fn build_hfs_plus_node_chain_image(leaf_nodes: usize) -> Vec<u8> {
    let block_size = 512u32;
    let total_blocks = (leaf_nodes as u32) + 16;
    let mut image = vec![0u8; total_blocks as usize * block_size as usize];
    let empty_fork = TestHfsFork {
        logical_size: 0,
        total_blocks: 0,
        extents: Vec::new(),
    };
    let catalog_fork = TestHfsFork {
        logical_size: (leaf_nodes as u64 + 1) * 512,
        total_blocks: leaf_nodes as u32 + 1,
        extents: vec![(4, leaf_nodes as u32 + 1)],
    };
    write_test_hfs_volume(
        &mut image,
        block_size,
        total_blocks,
        total_blocks / 2,
        &empty_fork,
        &catalog_fork,
        &empty_fork,
    );
    let header_node = 4 * 512usize;
    write_test_hfs_btree_header(
        &mut image[header_node..header_node + 512],
        512,
        leaf_nodes as u32 + 1,
        1,
        leaf_nodes as u32,
        0,
    );
    for index in 1..=leaf_nodes {
        let offset = (4 + index) * 512usize;
        let leaf = &mut image[offset..offset + 512];
        let forward = if index < leaf_nodes {
            index as u32 + 1
        } else {
            0
        };
        write_test_hfs_btree_leaf(leaf, 512, &[], forward);
    }
    image
}

#[test]
fn hfs_plus_traversal_detects_leaf_cycles_and_node_caps() {
    // Leaf forward link pointing back to itself is detected as a cycle.
    let mut cyclic = build_hfs_plus_catalog_image();
    let leaf_node = 8 * 512usize;
    put_u32_be(&mut cyclic, leaf_node, 1);
    let value = parse_hfs(&cyclic).unwrap();
    let traversal = &value["traversal"];
    assert_eq!(traversal["truncated"], true);
    assert_eq!(traversal["catalog_cycles"], 1);
    assert!(traversal["cycles"].as_u64().unwrap() >= 1);
    let paths: Vec<&str> = traversal["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["comp.bin", "docs", "docs/note.txt", "res.bin"]);

    // A leaf chain longer than the node cap stops at the explicit bound.
    let chained = build_hfs_plus_node_chain_image(HFS_TRAVERSAL_MAX_NODES + 1);
    let value = parse_hfs(&chained).unwrap();
    let traversal = &value["traversal"];
    assert_eq!(traversal["truncated"], true);
    assert_eq!(traversal["catalog_truncated"], true);
    assert_eq!(traversal["catalog_nodes_visited"], HFS_TRAVERSAL_MAX_NODES);
    assert_eq!(traversal["entry_count"], 0);
    assert_eq!(traversal["cycles"], 0);
}

#[test]
fn filesystem_metadata_diffs_are_structured() {
    let old = parse_fat(&build_fat12_image()).unwrap();
    let mut image = build_fat12_image();
    image[43..54].copy_from_slice(b"NEWVOL     ");
    let new = parse_fat(&image).unwrap();
    let diff = crate::diff::structured::compare_values("fat", &old, &new, 100);
    assert!(
        diff.changes
            .iter()
            .any(|change| change.path == "$.boot_sector.volume_label")
    );
}
