//! Unit tests for the bounded exFAT image parser.

use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;

fn put_u16_le(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32_le(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64_le(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn exfat_timestamp(year: i32, month: u16, day: u16, hour: u16, minute: u16, second: u16) -> u32 {
    let date = (((year - 1980) as u16) << 9) | (month << 5) | day;
    let time = (hour << 11) | (minute << 5) | (second / 2);
    (u32::from(date) << 16) | u32::from(time)
}

fn exfat_entry_set_full(
    name: &str,
    attributes: u16,
    first_cluster: u32,
    data_length: u64,
    valid_data_length: u64,
    stream_flags: u8,
    checksum_xor: u8,
) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let name_entry_count = units.len().div_ceil(15).max(1);
    let secondary_count = 1 + name_entry_count;
    let mut set = vec![0u8; (secondary_count + 1) * 32];
    let primary = &mut set[..32];
    primary[0] = 0x85;
    primary[1] = secondary_count as u8;
    primary[4..6].copy_from_slice(&attributes.to_le_bytes());
    let created = exfat_timestamp(2024, 5, 6, 7, 8, 10);
    let modified = exfat_timestamp(2024, 6, 7, 8, 9, 12);
    let accessed = exfat_timestamp(2024, 6, 8, 0, 0, 0);
    put_u32_le(primary, 8, created);
    put_u32_le(primary, 12, modified);
    put_u32_le(primary, 16, accessed);
    primary[20] = 25;
    primary[21] = 50;
    primary[22] = 0xfc; // -4 * 15 minutes
    primary[23] = 0;

    let stream = &mut set[32..64];
    stream[0] = 0xc0;
    stream[1] = stream_flags;
    stream[3] = units.len() as u8;
    put_u16_le(stream, 4, 0x1234);
    put_u64_le(stream, 8, valid_data_length);
    put_u32_le(stream, 20, first_cluster);
    put_u64_le(stream, 24, data_length);

    for (index, chunk) in units.chunks(15).enumerate() {
        let entry = &mut set[64 + index * 32..64 + index * 32 + 32];
        entry[0] = 0xc1;
        for (unit_index, unit) in chunk.iter().enumerate() {
            put_u16_le(entry, 2 + unit_index * 2, *unit);
        }
    }
    let checksum = exfat_set_checksum(&set);
    let stored = checksum ^ u16::from(checksum_xor);
    put_u16_le(&mut set[..32], 2, stored);
    set
}

fn exfat_entry_set(
    name: &str,
    attributes: u16,
    first_cluster: u32,
    data_length: u64,
    checksum_xor: u8,
) -> Vec<u8> {
    exfat_entry_set_full(
        name,
        attributes,
        first_cluster,
        data_length,
        data_length.saturating_sub(2),
        0x03,
        checksum_xor,
    )
}

fn exfat_image_skeleton(cluster_count: usize) -> Vec<u8> {
    let bytes_per_sector = 512usize;
    let fat_offset = 24usize;
    let fat_length = ((cluster_count + 2) * 4).div_ceil(bytes_per_sector);
    let cluster_heap_offset = fat_offset + fat_length;
    let volume_length = cluster_heap_offset + cluster_count;
    let mut image = vec![0u8; volume_length * bytes_per_sector];
    image[0] = 0xeb;
    image[1] = 0x76;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"EXFAT   ");
    put_u64_le(&mut image, 64, 2048);
    put_u64_le(&mut image, 72, volume_length as u64);
    put_u32_le(&mut image, 80, fat_offset as u32);
    put_u32_le(&mut image, 84, fat_length as u32);
    put_u32_le(&mut image, 88, cluster_heap_offset as u32);
    put_u32_le(&mut image, 92, cluster_count as u32);
    put_u32_le(&mut image, 96, 2);
    put_u32_le(&mut image, 100, 0x1234_abcd);
    put_u16_le(&mut image, 104, 0x0100);
    put_u16_le(&mut image, 106, 0);
    image[108] = 9;
    image[109] = 0;
    image[110] = 1;
    image[111] = 0x80;
    image[112] = 50;
    put_u16_le(&mut image, 510, 0xaa55);
    let fat_offset_bytes = fat_offset * bytes_per_sector;
    let set_fat = |image: &mut Vec<u8>, cluster: usize, value: u32| {
        let offset = fat_offset_bytes + cluster * 4;
        put_u32_le(image, offset, value);
    };
    set_fat(&mut image, 0, 0xffff_fff8);
    set_fat(&mut image, 1, 0xffff_ffff);
    for cluster in 2..cluster_count + 2 {
        set_fat(&mut image, cluster, 0xffff_ffff);
    }
    image
}

fn build_exfat_tree() -> Vec<u8> {
    let mut image = exfat_image_skeleton(24);
    let heap = 25 * 512;
    let cluster = |cluster: usize| heap + (cluster - 2) * 512;
    let root_entries = [
        exfat_entry_set_full("ROOT.TXT", 0x20, 3, 5, 5, 0x00, 0),
        exfat_entry_set_full("EMPTY.TXT", 0x20, 0, 0, 0, 0x00, 0),
        exfat_entry_set_full("Sub", 0x10, 4, 0, 0, 0x00, 0),
    ];
    let mut cursor = cluster(2);
    for entry in root_entries {
        image[cursor..cursor + entry.len()].copy_from_slice(&entry);
        cursor += entry.len();
    }
    let sub_entries = [
        exfat_entry_set_full("CHILD.TXT", 0x20, 5, 5, 5, 0x00, 0),
        exfat_entry_set_full("Deep", 0x10, 6, 0, 0, 0x00, 0),
    ];
    let mut cursor = cluster(4);
    for entry in sub_entries {
        image[cursor..cursor + entry.len()].copy_from_slice(&entry);
        cursor += entry.len();
    }
    let deep_entries = [exfat_entry_set_full("LEAF.BIN", 0x20, 7, 3, 3, 0x02, 0)];
    let mut cursor = cluster(6);
    for entry in deep_entries {
        image[cursor..cursor + entry.len()].copy_from_slice(&entry);
        cursor += entry.len();
    }
    image[cluster(3)..cluster(3) + 5].copy_from_slice(b"hello");
    image[cluster(5)..cluster(5) + 5].copy_from_slice(b"child");
    image[cluster(7)..cluster(7) + 3].copy_from_slice(&[1, 2, 3]);
    image
}

fn build_exfat_root_entries(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut image = exfat_image_skeleton(8);
    let heap = 25 * 512;
    let mut cursor = heap;
    for entry in entries {
        image[cursor..cursor + entry.len()].copy_from_slice(entry);
        cursor += entry.len();
    }
    image
}

fn build_exfat(volume_label: &str, file_name: &str, checksum_xor: u8) -> Vec<u8> {
    let bytes_per_sector = 512usize;
    let fat_offset = 24usize;
    let fat_length = 1usize;
    let cluster_heap_offset = 25usize;
    let cluster_count = 16usize;
    let volume_length = cluster_heap_offset + cluster_count * 2;
    let mut image = vec![0u8; volume_length * bytes_per_sector];
    image[0] = 0xeb;
    image[1] = 0x76;
    image[2] = 0x90;
    image[3..11].copy_from_slice(b"EXFAT   ");
    // Bytes 11..64 are MustBeZero.
    put_u64_le(&mut image, 64, 2048);
    put_u64_le(&mut image, 72, volume_length as u64);
    put_u32_le(&mut image, 80, fat_offset as u32);
    put_u32_le(&mut image, 84, fat_length as u32);
    put_u32_le(&mut image, 88, cluster_heap_offset as u32);
    put_u32_le(&mut image, 92, cluster_count as u32);
    put_u32_le(&mut image, 96, 2);
    put_u32_le(&mut image, 100, 0x1234_abcd);
    put_u16_le(&mut image, 104, 0x0100);
    put_u16_le(&mut image, 106, 0);
    image[108] = 9;
    image[109] = 1;
    image[110] = 1;
    image[111] = 0x80;
    image[112] = 50;
    put_u16_le(&mut image, 510, 0xaa55);

    let fat_offset_bytes = fat_offset * bytes_per_sector;
    let set_fat = |image: &mut Vec<u8>, cluster: usize, value: u32| {
        let offset = fat_offset_bytes + cluster * 4;
        put_u32_le(image, offset, value);
    };
    set_fat(&mut image, 0, 0xffff_fff8);
    set_fat(&mut image, 1, 0xffff_ffff);
    set_fat(&mut image, 2, 0xffff_ffff); // root directory
    set_fat(&mut image, 3, 4);
    set_fat(&mut image, 4, 0xffff_ffff);
    set_fat(&mut image, 5, 6);
    set_fat(&mut image, 6, 5);
    set_fat(&mut image, 7, 0xffff_fff7);
    set_fat(&mut image, 8, 2);

    let root_offset = cluster_heap_offset * bytes_per_sector;
    let mut cursor = root_offset;
    let mut label_entry = [0u8; 32];
    label_entry[0] = 0x83;
    let label_units: Vec<u16> = volume_label.encode_utf16().take(11).collect();
    label_entry[1] = label_units.len() as u8;
    for (index, unit) in label_units.iter().enumerate() {
        put_u16_le(&mut label_entry, 2 + index * 2, *unit);
    }
    image[cursor..cursor + 32].copy_from_slice(&label_entry);
    cursor += 32;

    let file_set = exfat_entry_set(file_name, 0x20, 3, 4096, checksum_xor);
    image[cursor..cursor + file_set.len()].copy_from_slice(&file_set);
    cursor += file_set.len();

    let directory_set = exfat_entry_set("SubDir", 0x10, 8, 0, 0);
    image[cursor..cursor + directory_set.len()].copy_from_slice(&directory_set);
    cursor += directory_set.len();
    // End-of-directory marker is already zero at `cursor`.
    let _ = cursor;
    image
}

#[test]
fn exfat_parser_reads_boot_fat_summary_and_root_entries() {
    let image = build_exfat("TESTVOL", "HELLO.TXT", 0);
    assert!(is_exfat_boot(&image));
    let value = parse_exfat(&image).unwrap();
    assert_eq!(value["format"], "exfat");
    let boot = &value["boot_sector"];
    assert_eq!(boot["oem_id"], "EXFAT");
    assert_eq!(boot["bytes_per_sector"], 512);
    assert_eq!(boot["sectors_per_cluster"], 2);
    assert_eq!(boot["cluster_bytes"], 1024);
    assert_eq!(boot["fat_offset"], 24);
    assert_eq!(boot["fat_length"], 1);
    assert_eq!(boot["cluster_heap_offset"], 25);
    assert_eq!(boot["cluster_count"], 16);
    assert_eq!(boot["root_directory_cluster"], 2);
    assert_eq!(boot["volume_serial"], "1234abcd");
    assert_eq!(boot["file_system_revision"], "1.00");
    assert_eq!(boot["active_fat"], 0);
    assert_eq!(boot["boot_signature"], "0xaa55");

    let fat = &value["fat"];
    assert_eq!(fat["clusters"], 16);
    assert_eq!(fat["scanned_clusters"], 16);
    assert_eq!(fat["free"], 9);
    assert_eq!(fat["used"], 6);
    assert_eq!(fat["eof"], 2);
    assert_eq!(fat["bad"], 1);
    assert_eq!(fat["reserved"], 0);
    assert_eq!(fat["invalid_links"], 0);
    assert_eq!(fat["cycle_count"], 1);
    assert_eq!(fat["truncated"], false);
    assert!(
        fat["cycle_examples"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(5))
    );

    let root = &value["root_directory"];
    assert_eq!(root["first_cluster"], 2);
    assert_eq!(root["cluster_chain"], serde_json::json!([2]));
    assert_eq!(root["volume_label"], "TESTVOL");
    assert_eq!(root["entry_count"], 2);
    assert_eq!(root["truncated"], false);
    assert_eq!(root["cycle"], false);
    assert_eq!(root["end_marker"], true);
    let file = &root["entries"][0];
    assert_eq!(file["name"], "HELLO.TXT");
    assert_eq!(file["kind"], "file");
    assert_eq!(file["directory"], false);
    assert_eq!(file["checksum_valid"], true);
    assert_eq!(file["created"], "2024-05-06T07:08:10");
    assert_eq!(file["modified"], "2024-06-07T08:09:12");
    assert_eq!(file["accessed"], "2024-06-08T00:00:00");
    assert_eq!(file["create_10ms_increment"], 25);
    assert_eq!(file["create_utc_offset"], -4);
    assert!(
        file["attributes"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("archive"))
    );
    assert_eq!(file["stream"]["first_cluster"], 3);
    assert_eq!(file["stream"]["data_length"], 4096);
    assert_eq!(file["stream"]["valid_data_length"], 4094);
    assert_eq!(file["stream"]["name_length"], 9);
    assert_eq!(file["stream"]["allocation_possible"], true);
    assert_eq!(file["stream"]["no_fat_chain"], true);
    assert!(file["raw_sha256"].is_string());

    let directory = &root["entries"][1];
    assert_eq!(directory["name"], "SubDir");
    assert_eq!(directory["kind"], "directory");
    assert_eq!(directory["directory"], true);
    assert_eq!(directory["stream"]["first_cluster"], 8);
    assert_eq!(value["truncated"], false);
}

#[test]
fn exfat_detection_and_validation_reject_implausible_boots() {
    let image = build_exfat("TESTVOL", "A.TXT", 0);
    assert!(is_exfat_boot(&image));
    assert!(parse_exfat(&image).is_ok());
    assert!(!is_exfat_boot(&[0u8; 128]));
    assert!(parse_exfat(&[0u8; 128]).is_err());

    let mut bad_oem = image.clone();
    bad_oem[3..11].copy_from_slice(b"NOTEXFAT");
    assert!(!is_exfat_boot(&bad_oem));
    assert!(parse_exfat(&bad_oem).is_err());

    let mut bad_signature = image.clone();
    bad_signature[510..512].copy_from_slice(&0u16.to_le_bytes());
    assert!(!is_exfat_boot(&bad_signature));
    assert!(parse_exfat(&bad_signature).is_err());

    let mut bad_reserved = image.clone();
    bad_reserved[20] = 1;
    assert!(!is_exfat_boot(&bad_reserved));
    assert!(parse_exfat(&bad_reserved).is_err());

    let mut bad_shift = image.clone();
    bad_shift[108] = 13;
    assert!(!is_exfat_boot(&bad_shift));
    assert!(parse_exfat(&bad_shift).is_err());

    let mut bad_cluster_count = image.clone();
    put_u32_le(&mut bad_cluster_count, 92, 0xffff_fff6);
    assert!(!is_exfat_boot(&bad_cluster_count));
    assert!(parse_exfat(&bad_cluster_count).is_err());

    let mut bad_fat_count = image.clone();
    bad_fat_count[110] = 3;
    assert!(!is_exfat_boot(&bad_fat_count));
    assert!(parse_exfat(&bad_fat_count).is_err());

    let mut bad_root = image.clone();
    put_u32_le(&mut bad_root, 96, 0);
    assert!(!is_exfat_boot(&bad_root));
    assert!(parse_exfat(&bad_root).is_err());

    let mut bad_active_fat = image.clone();
    put_u16_le(&mut bad_active_fat, 106, 1);
    assert!(!is_exfat_boot(&bad_active_fat));
    assert!(parse_exfat(&bad_active_fat).is_err());

    assert!(parse_exfat(&image[..200]).is_err());
}

#[test]
fn exfat_entry_set_checksum_and_invalid_entries_are_reported() {
    let image = build_exfat("TESTVOL", "HELLO.TXT", 0x55);
    let value = parse_exfat(&image).unwrap();
    let root = &value["root_directory"];
    assert_eq!(root["entry_count"], 2);
    assert_eq!(root["entries"][0]["checksum_valid"], false);
    assert_eq!(root["entries"][1]["checksum_valid"], true);

    // Corrupt the stream extension entry type of the first set; the set must
    // be skipped without desynchronising the following entry set.
    let mut malformed = image.clone();
    let root_offset = 25 * 512 + 32;
    malformed[root_offset + 32] = 0x40;
    let value = parse_exfat(&malformed).unwrap();
    let root = &value["root_directory"];
    assert_eq!(root["entry_count"], 1);
    assert_eq!(root["invalid_entry_sets"], 1);
    assert_eq!(root["entries"][0]["name"], "SubDir");

    // Out-of-range FAT link counts as an invalid link.
    let mut bad_link = image.clone();
    let fat_offset = 24 * 512;
    put_u32_le(&mut bad_link, fat_offset + 3 * 4, 99);
    let value = parse_exfat(&bad_link).unwrap();
    assert_eq!(value["fat"]["invalid_links"], 1);
    assert_eq!(value["fat"]["used"], 6);
}

#[test]
fn exfat_root_chain_cycle_and_truncation_are_bounded() {
    let mut cyclic = build_exfat("TESTVOL", "A.TXT", 0);
    let fat_offset = 24 * 512;
    put_u32_le(&mut cyclic, fat_offset + 2 * 4, 3);
    put_u32_le(&mut cyclic, fat_offset + 3 * 4, 2);
    let value = parse_exfat(&cyclic).unwrap();
    let root = &value["root_directory"];
    assert_eq!(root["cluster_chain"], serde_json::json!([2, 3]));
    assert_eq!(root["cycle"], true);
    assert_eq!(root["entry_count"], 2);

    let truncated = build_exfat("TESTVOL", "A.TXT", 0);
    let cut = 25 * 512 + 256;
    let value = parse_exfat(&truncated[..cut]).unwrap();
    assert_eq!(value["root_directory"]["truncated"], true);
    assert_eq!(value["truncated"], true);
}

#[test]
fn exfat_survives_generic_malformed_corpus() {
    let seed = build_exfat("VOL", "FILE.TXT", 0);
    malicious::audit_parser("exfat", &seed, &[], parse_exfat);
}

#[test]
fn exfat_recursive_traversal_reads_nested_payloads_and_normalized_paths() {
    let image = build_exfat_tree();
    let value = parse_exfat(&image).unwrap();
    assert_eq!(value["truncated"], false);
    let filesystem = &value["filesystem"];
    assert_eq!(filesystem["truncated"], false);
    assert_eq!(filesystem["cycle"], false);
    assert_eq!(filesystem["rejected_path_count"], 0);
    let entries = filesystem["entries"].as_array().unwrap();
    let paths: Vec<&str> = entries
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert_eq!(
        paths,
        vec![
            "EMPTY.TXT",
            "ROOT.TXT",
            "Sub",
            "Sub/CHILD.TXT",
            "Sub/Deep",
            "Sub/Deep/LEAF.BIN",
        ]
    );
    let root_txt = entries
        .iter()
        .find(|entry| entry["path"] == "ROOT.TXT")
        .unwrap();
    assert_eq!(root_txt["kind"], "file");
    assert_eq!(root_txt["declared_size"], 5);
    assert_eq!(root_txt["bytes_read"], 5);
    assert_eq!(root_txt["sha256"], hex(&Sha256::digest(b"hello")));
    assert_eq!(root_txt["truncated"], false);
    let leaf = entries
        .iter()
        .find(|entry| entry["path"] == "Sub/Deep/LEAF.BIN")
        .unwrap();
    assert_eq!(leaf["bytes_read"], 3);
    assert_eq!(leaf["sha256"], hex(&Sha256::digest([1u8, 2, 3])));
    let root = &value["root_directory"];
    assert_eq!(root["entries"][0]["path"], "ROOT.TXT");
    assert_eq!(
        root["entries"][0]["payload"]["sha256"],
        hex(&Sha256::digest(b"hello"))
    );
    assert_eq!(root["entries"][0]["payload"]["preview_text"], "hello");
    assert_eq!(root["entries"][1]["payload"]["bytes_read"], 0);
    assert_eq!(
        root["entries"][1]["payload"]["sha256"],
        hex(&Sha256::digest(b""))
    );
    let sub = &root["entries"][2];
    assert_eq!(sub["path"], "Sub");
    assert_eq!(sub["children"][0]["name"], "CHILD.TXT");
    assert_eq!(sub["children"][0]["path"], "Sub/CHILD.TXT");
    assert_eq!(
        sub["children"][0]["payload"]["sha256"],
        hex(&Sha256::digest(b"child"))
    );
    assert_eq!(sub["children"][1]["path"], "Sub/Deep");
    assert_eq!(
        sub["children"][1]["children"][0]["path"],
        "Sub/Deep/LEAF.BIN"
    );
    assert_eq!(
        sub["children"][1]["children"][0]["payload"]["preview_hex"],
        "010203"
    );
}

#[test]
fn exfat_traversal_rejects_path_traversal_names() {
    let image = build_exfat_root_entries(&[
        exfat_entry_set_full("bad/name", 0x20, 0, 0, 0, 0x00, 0),
        exfat_entry_set_full("..", 0x20, 0, 0, 0, 0x00, 0),
        exfat_entry_set_full("ok.txt", 0x20, 0, 0, 0, 0x00, 0),
    ]);
    let value = parse_exfat(&image).unwrap();
    let root = &value["root_directory"];
    assert_eq!(root["entry_count"], 3);
    assert_eq!(root["entries"][0]["path_valid"], false);
    assert_eq!(root["entries"][0]["path_error"], "path_separator");
    assert!(root["entries"][0].get("payload").is_none());
    assert_eq!(root["entries"][1]["path_valid"], false);
    assert_eq!(root["entries"][1]["path_error"], "dot_segment");
    assert_eq!(root["entries"][2]["path_valid"], true);
    assert_eq!(root["entries"][2]["path"], "ok.txt");
    let filesystem = &value["filesystem"];
    assert_eq!(filesystem["rejected_path_count"], 2);
    assert_eq!(filesystem["rejected_paths"][0]["name"], "..");
    assert_eq!(filesystem["rejected_paths"][0]["reason"], "dot_segment");
    assert_eq!(filesystem["rejected_paths"][1]["name"], "bad/name");
    assert_eq!(filesystem["rejected_paths"][1]["reason"], "path_separator");
    let paths: Vec<&str> = filesystem["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert_eq!(paths, vec!["ok.txt"]);
}

#[test]
fn exfat_directory_cycle_and_file_chain_cycle_are_bounded() {
    let mut image = build_exfat_tree();
    let heap = 25 * 512;
    let cluster = |cluster: usize| heap + (cluster - 2) * 512;
    // Point Deep (second entry set in Sub cluster) back to Sub cluster 4.
    let deep_stream = cluster(4) + 96 + 32;
    put_u32_le(&mut image, deep_stream + 20, 4);
    let value = parse_exfat(&image).unwrap();
    let filesystem = &value["filesystem"];
    assert_eq!(filesystem["cycle"], true);
    assert_eq!(filesystem["truncated"], true);
    let sub = &value["root_directory"]["entries"][2];
    let deep = &sub["children"][1];
    assert_eq!(deep["name"], "Deep");
    assert_eq!(deep["directory_cycle"], true);
    assert_eq!(deep["children_truncated"], true);
    assert_eq!(deep["children"].as_array().map(Vec::len), Some(0));
    assert_eq!(value["truncated"], true);

    let mut file_cycle = build_exfat_tree();
    let fat_offset_bytes = 24 * 512;
    put_u32_le(&mut file_cycle, fat_offset_bytes + 3 * 4, 3);
    // Grow ROOT.TXT past one cluster so the FAT self-loop is observed.
    put_u64_le(&mut file_cycle, cluster(2) + 32 + 24, 1000);
    let value = parse_exfat(&file_cycle).unwrap();
    let root_txt = &value["root_directory"]["entries"][0];
    assert_eq!(root_txt["payload"]["cycle"], true);
    assert_eq!(root_txt["payload"]["truncated"], true);
    assert_eq!(root_txt["payload"]["bytes_read"], 512);
    assert_eq!(value["filesystem"]["cycle"], true);
    assert_eq!(value["filesystem"]["truncated"], true);
    assert_eq!(value["truncated"], true);
}

#[test]
fn exfat_depth_cap_and_payload_cap_are_marked() {
    // Build a chain of nested directories longer than the depth bound.
    let levels = 10usize;
    let cluster_count = levels + 6;
    let mut image = exfat_image_skeleton(cluster_count);
    let fat_length = ((cluster_count + 2) * 4).div_ceil(512);
    let heap = (24 + fat_length) * 512;
    let cluster = |cluster: usize| heap + (cluster - 2) * 512;
    let root_entries = [exfat_entry_set_full("D0", 0x10, 3, 0, 0, 0x00, 0)];
    let mut cursor = cluster(2);
    for entry in root_entries {
        image[cursor..cursor + entry.len()].copy_from_slice(&entry);
        cursor += entry.len();
    }
    for level in 0..levels {
        let dir_cluster = 3 + level;
        let entries = if level + 1 < levels {
            vec![exfat_entry_set_full(
                &format!("D{}", level + 1),
                0x10,
                (dir_cluster + 1) as u32,
                0,
                0,
                0x00,
                0,
            )]
        } else {
            vec![exfat_entry_set_full(
                "BOTTOM.TXT",
                0x20,
                (dir_cluster + 1) as u32,
                5,
                5,
                0x00,
                0,
            )]
        };
        let mut cursor = cluster(dir_cluster);
        for entry in entries {
            image[cursor..cursor + entry.len()].copy_from_slice(&entry);
            cursor += entry.len();
        }
    }
    let value = parse_exfat(&image).unwrap();
    let filesystem = &value["filesystem"];
    assert_eq!(filesystem["depth_truncated"], true);
    assert_eq!(filesystem["truncated"], true);
    assert_eq!(value["truncated"], true);
    let paths: Vec<&str> = filesystem["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert!(paths.contains(&"D0/D1/D2/D3/D4/D5/D6/D7"));
    assert!(!paths.iter().any(|path| path.contains("BOTTOM.TXT")));

    // Payload cap: declare a large file with enough contiguous clusters.
    let cluster_count = 1100usize;
    let mut large = exfat_image_skeleton(cluster_count);
    let fat_length = ((cluster_count + 2) * 4).div_ceil(512);
    let heap = (24 + fat_length) * 512;
    let declared = EXFAT_MAX_FILE_PAYLOAD_BYTES as u64 + 4096;
    let entry = exfat_entry_set_full("BIG.BIN", 0x20, 3, declared, declared, 0x02, 0);
    large[heap..heap + entry.len()].copy_from_slice(&entry);
    // Place deterministic bytes in the first clusters.
    let data_start = heap + 512;
    for (index, byte) in large[data_start..data_start + 4096].iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    let value = parse_exfat(&large).unwrap();
    let filesystem = &value["filesystem"];
    assert_eq!(filesystem["payload_truncated"], true);
    assert_eq!(filesystem["truncated"], true);
    let big = &value["root_directory"]["entries"][0];
    assert_eq!(big["payload"]["declared_size"], declared);
    assert_eq!(
        big["payload"]["bytes_read"],
        EXFAT_MAX_FILE_PAYLOAD_BYTES as u64
    );
    assert_eq!(big["payload"]["truncated"], true);
    assert_eq!(big["payload"]["clusters"], EXFAT_MAX_CHAIN_CLUSTERS);
    assert_eq!(value["truncated"], true);
}
