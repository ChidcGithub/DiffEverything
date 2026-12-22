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
