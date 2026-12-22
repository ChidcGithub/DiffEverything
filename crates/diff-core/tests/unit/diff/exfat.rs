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

fn exfat_entry_set(
    name: &str,
    attributes: u16,
    first_cluster: u32,
    data_length: u64,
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
    stream[1] = 0x03;
    stream[3] = units.len() as u8;
    put_u16_le(stream, 4, 0x1234);
    put_u64_le(stream, 8, data_length.saturating_sub(2));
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
