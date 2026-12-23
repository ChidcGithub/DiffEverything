//! Unit tests for the bounded ECMA-167/UDF image parser.

use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;

const VDS_START: usize = 257;
const PARTITION_START: usize = 263;
const TOTAL_SECTORS: usize = 266;

fn put_u16_le(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32_le(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64_le(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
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
    field[0] = 0;
    let info = b"OSTA Compressed Unicode";
    let length = info.len().min(field.len().saturating_sub(1));
    field[1..1 + length].copy_from_slice(&info[..length]);
}

fn write_long_ad(field: &mut [u8], length: u32, logical_block: u32, partition_ref: u16) {
    field.fill(0);
    put_u32_le(field, 0, length);
    put_u32_le(field, 4, logical_block);
    put_u16_le(field, 8, partition_ref);
}

fn write_timestamp(field: &mut [u8]) {
    field.fill(0);
    put_u16_le(field, 0, 0); // UTC, zero timezone
    put_u16_le(field, 2, 2024);
    field[4] = 5;
    field[5] = 6;
    field[6] = 7;
    field[7] = 8;
    field[8] = 9;
}

fn seal_tag(block: &mut [u8], identifier: u16, location: u32) {
    put_u16_le(block, 0, identifier);
    put_u16_le(block, 2, 2);
    block[4] = 0; // checksum placeholder
    block[5] = 0;
    put_u16_le(block, 6, 1); // serial number
    put_u16_le(block, 8, 0); // CRC
    put_u16_le(block, 10, 0); // CRC length
    put_u32_le(block, 12, location);
    let mut checksum = 0u8;
    for (index, &byte) in block.iter().take(16).enumerate() {
        if index != 4 {
            checksum = checksum.wrapping_add(byte);
        }
    }
    block[4] = checksum;
}

fn build_fid(name: &str, characteristics: u8, icb_block: u32) -> Vec<u8> {
    let name_bytes = [&[8u8][..], name.as_bytes()].concat();
    let record_length = (38 + name_bytes.len()).div_ceil(4) * 4;
    let mut fid = vec![0u8; record_length];
    put_u16_le(&mut fid, 16, 1); // file version
    fid[18] = characteristics;
    fid[19] = name_bytes.len() as u8;
    write_long_ad(&mut fid[20..36], 2048, icb_block, 0);
    put_u16_le(&mut fid, 36, 0); // length of implementation use
    fid[38..38 + name_bytes.len()].copy_from_slice(&name_bytes);
    seal_tag(&mut fid[..16], TAG_IDENT_FID, 0);
    fid
}

fn directory_bytes(kind: &str) -> Vec<u8> {
    if kind == "cycle" {
        return build_fid("A", 0, 3);
    }
    let mut data = Vec::new();
    data.extend_from_slice(&build_fid(".", 0x02, 1));
    data.extend_from_slice(&build_fid("..", 0x0a, 1));
    data.extend_from_slice(&build_fid("HELLO.TXT", 0x00, 3));
    data.extend_from_slice(&build_fid("SUBDIR", 0x02, 4));
    data
}

fn build_udf(volume_identifier: &str, logical_volume_identifier: &str, root_mode: &str) -> Vec<u8> {
    let mut image = vec![0u8; TOTAL_SECTORS * UDF_SECTOR_SIZE];

    for (sector, ident) in [
        (16usize, b"BEA01"),
        (17usize, b"NSR03"),
        (18usize, b"TEA01"),
    ] {
        let base = sector * UDF_SECTOR_SIZE;
        image[base + 1..base + 6].copy_from_slice(ident);
        image[base + 6] = 1;
    }

    let directory = directory_bytes(root_mode);
    let cycle_mode = root_mode == "cycle";

    // Anchor at sector 256.
    {
        let base = 256 * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u32_le(block, 16, (6 * UDF_SECTOR_SIZE) as u32);
        put_u32_le(block, 20, VDS_START as u32);
        put_u32_le(block, 24, 0);
        put_u32_le(block, 28, 0);
        seal_tag(block, TAG_IDENT_AVDP, 256);
    }

    // Primary Volume Descriptor.
    {
        let base = VDS_START * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u32_le(block, 16, 1);
        put_u32_le(block, 20, 0);
        write_dstring(&mut block[24..56], volume_identifier);
        put_u16_le(block, 56, 1);
        put_u16_le(block, 58, 1);
        put_u16_le(block, 60, 2);
        put_u16_le(block, 62, 2);
        put_u32_le(block, 64, 1);
        put_u32_le(block, 68, 1);
        write_dstring(&mut block[72..200], "VOLSET");
        write_charspec(&mut block[200..264]);
        write_charspec(&mut block[264..328]);
        write_regid(&mut block[344..376], "APP", &[0u8; 8]);
        write_timestamp(&mut block[376..388]);
        write_regid(&mut block[388..420], "IMPL", &[0u8; 8]);
        put_u16_le(block, 488, 1);
        seal_tag(block, TAG_IDENT_PVD, VDS_START as u32);
    }

    // Partition Descriptor.
    {
        let base = (VDS_START + 1) * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u32_le(block, 16, 2);
        put_u16_le(block, 20, 1);
        put_u16_le(block, 22, 0);
        write_regid(&mut block[24..56], "+NSR03", &[0u8; 8]);
        put_u32_le(block, 184, 3);
        put_u32_le(block, 188, PARTITION_START as u32);
        put_u32_le(block, 192, 3);
        write_regid(&mut block[196..228], "PARTIMPL", &[0u8; 8]);
        seal_tag(block, TAG_IDENT_PD, (VDS_START + 1) as u32);
    }

    // Logical Volume Descriptor.
    {
        let base = (VDS_START + 2) * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u32_le(block, 16, 3);
        write_charspec(&mut block[20..84]);
        write_dstring(&mut block[84..212], logical_volume_identifier);
        put_u32_le(block, 212, 2048);
        let mut domain_suffix = [0u8; 8];
        put_u16_le(&mut domain_suffix, 0, 0x0201);
        write_regid(&mut block[216..248], "*OSTA UDF Compliant", &domain_suffix);
        write_long_ad(&mut block[248..264], 2048, 0, 0);
        put_u32_le(block, 264, 6);
        put_u32_le(block, 268, 1);
        write_regid(&mut block[272..304], "IMPLVD", &[0u8; 8]);
        block[432..440].fill(0);
        block[440..446].copy_from_slice(&[1, 6, 1, 0, 0, 0]);
        seal_tag(block, TAG_IDENT_LVD, (VDS_START + 2) as u32);
    }

    // Implementation Use Volume Descriptor.
    {
        let base = (VDS_START + 3) * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u32_le(block, 16, 4);
        write_regid(&mut block[20..52], "IUIMPL", &[0u8; 8]);
        let imp_use = &mut block[52..512];
        write_charspec(&mut imp_use[0..64]);
        write_dstring(&mut imp_use[64..192], logical_volume_identifier);
        write_dstring(&mut imp_use[192..228], "INFO1");
        write_dstring(&mut imp_use[228..264], "INFO2");
        write_dstring(&mut imp_use[264..300], "INFO3");
        write_regid(&mut imp_use[300..332], "INNER", &[0u8; 8]);
        seal_tag(block, TAG_IDENT_IUVD, (VDS_START + 3) as u32);
    }

    // Unallocated Space Descriptor.
    {
        let base = (VDS_START + 4) * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u32_le(block, 16, 5);
        put_u32_le(block, 20, 1);
        put_u32_le(block, 24, 4096);
        put_u32_le(block, 28, 100);
        seal_tag(block, TAG_IDENT_USD, (VDS_START + 4) as u32);
    }

    // Terminating Descriptor.
    {
        let base = (VDS_START + 5) * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        seal_tag(block, TAG_IDENT_TD, (VDS_START + 5) as u32);
    }

    // File Set Descriptor at partition logical block 0.
    {
        let base = PARTITION_START * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        write_timestamp(&mut block[16..28]);
        put_u16_le(block, 28, 2);
        put_u16_le(block, 30, 2);
        put_u32_le(block, 40, 1);
        put_u32_le(block, 44, 0);
        write_dstring(&mut block[112..240], logical_volume_identifier);
        write_dstring(&mut block[304..336], "FILESET");
        write_long_ad(&mut block[400..416], 2048, 1, 0);
        let mut domain_suffix = [0u8; 8];
        put_u16_le(&mut domain_suffix, 0, 0x0201);
        write_regid(&mut block[416..448], "*OSTA UDF Compliant", &domain_suffix);
        seal_tag(block, TAG_IDENT_FSD, 0);
    }

    // Root File Entry at partition logical block 1.
    {
        let base = (PARTITION_START + 1) * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u16_le(block, 20, 4); // strategy type 4
        put_u16_le(block, 24, 1); // num entries
        block[27] = 4; // directory
        put_u16_le(block, 34, 0); // short_ad
        put_u32_le(block, 36, 1000);
        put_u32_le(block, 40, 1000);
        put_u32_le(block, 44, 0o755);
        put_u16_le(block, 48, 1);
        put_u64_le(block, 56, directory.len() as u64);
        put_u64_le(block, 64, 1);
        write_timestamp(&mut block[72..84]);
        write_timestamp(&mut block[84..96]);
        write_timestamp(&mut block[96..108]);
        write_regid(&mut block[128..160], "FEIMPL", &[0u8; 8]);
        put_u64_le(block, 160, 0x1234);
        put_u32_le(block, 168, 0);
        if cycle_mode {
            put_u64_le(block, 56, 80);
            put_u32_le(block, 172, 16);
            put_u32_le(block, 176, 40);
            put_u32_le(block, 180, 2);
            put_u32_le(block, 184, 40);
            put_u32_le(block, 188, 2);
        } else {
            put_u32_le(block, 172, 8);
            put_u32_le(block, 176, 2048);
            put_u32_le(block, 180, 2);
        }
        seal_tag(block, TAG_IDENT_FE, 1);
    }

    // Root directory data at partition logical block 2.
    {
        let base = (PARTITION_START + 2) * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        let copy_len = directory.len().min(block.len());
        block[..copy_len].copy_from_slice(&directory[..copy_len]);
    }

    image
}

#[test]
fn udf_parser_reads_volume_descriptors_and_root_directory() {
    let image = build_udf("OLDVOL", "OLDLV", "normal");
    assert!(is_udf_volume(&image));
    let value = parse_udf(&image).unwrap();
    assert_eq!(value["format"], "udf");
    assert_eq!(value["volume_recognition"]["present"], true);
    assert_eq!(
        value["volume_recognition"]["descriptors"],
        serde_json::json!(["BEA01", "NSR03", "TEA01"])
    );
    assert_eq!(value["volume_recognition"]["nsr_version"], "NSR03");
    assert_eq!(value["anchor"]["sector"], 256);
    assert_eq!(
        value["anchor"]["main_volume_descriptor_sequence"]["location"],
        257
    );
    assert_eq!(
        value["anchor"]["main_volume_descriptor_sequence"]["extent_length"],
        6 * 2048
    );
    assert_eq!(value["anchor"]["tag"]["identifier"], 2);

    let vds = &value["volume_descriptor_sequence"];
    assert_eq!(vds["location"], 257);
    assert_eq!(vds["descriptor_count"], 6);
    assert_eq!(vds["truncated"], false);
    assert_eq!(vds["used_reserve_extent"], false);
    assert_eq!(vds["primary"]["volume_identifier"], "OLDVOL");
    assert_eq!(vds["primary"]["volume_set_identifier"], "VOLSET");
    assert_eq!(
        vds["primary"]["recording_date_and_time"]["iso"],
        "2024-05-06T07:08:09"
    );
    assert_eq!(vds["primary"]["recording_date_and_time"]["type"], 0);
    assert_eq!(
        vds["primary"]["application_identifier"]["identifier"],
        "APP"
    );
    assert_eq!(
        vds["primary"]["implementation_identifier"]["identifier"],
        "IMPL"
    );
    assert_eq!(vds["primary"]["flags"], 1);

    let partition = &vds["partitions"][0];
    assert_eq!(partition["partition_number"], 0);
    assert_eq!(partition["partition_allocated"], true);
    assert_eq!(partition["partition_contents"]["identifier"], "+NSR03");
    assert_eq!(partition["access_type"], 3);
    assert_eq!(partition["access_type_name"], "rewritable");
    assert_eq!(partition["partition_starting_location"], 263);
    assert_eq!(partition["partition_length"], 3);
    assert_eq!(
        partition["implementation_identifier"]["identifier"],
        "PARTIMPL"
    );

    let lvd = &vds["logical_volume"];
    assert_eq!(lvd["logical_volume_identifier"], "OLDLV");
    assert_eq!(lvd["logical_block_size"], 2048);
    assert_eq!(
        lvd["domain_identifier"]["identifier"],
        "*OSTA UDF Compliant"
    );
    assert_eq!(lvd["domain_identifier"]["revision"], "2.01");
    assert_eq!(lvd["contents_use"]["logical_block"], 0);
    assert_eq!(lvd["contents_use"]["partition_ref"], 0);
    assert_eq!(lvd["partition_maps"][0]["map_type"], 1);
    assert_eq!(lvd["partition_maps"][0]["partition_number"], 0);
    assert_eq!(lvd["implementation_identifier"]["identifier"], "IMPLVD");

    assert_eq!(
        vds["implementation_use"][0]["implementation_identifier"]["identifier"],
        "IUIMPL"
    );
    assert_eq!(
        vds["implementation_use"][0]["logical_volume_identifier"],
        "OLDLV"
    );
    assert_eq!(vds["implementation_use"][0]["lv_info1"], "INFO1");
    assert_eq!(
        vds["unallocated_space"][0]["number_of_allocation_descriptors"],
        1
    );
    assert_eq!(
        vds["unallocated_space"][0]["allocation_descriptors"][0]["extent_length"],
        4096
    );
    assert_eq!(
        vds["unallocated_space"][0]["allocation_descriptors"][0]["location"],
        100
    );
    assert!(vds["terminating"].is_object());

    assert_eq!(value["volume_identifier"], "OLDVOL");
    assert_eq!(value["volume_set_identifier"], "VOLSET");
    assert_eq!(value["logical_volume_identifier"], "OLDLV");
    assert_eq!(value["logical_block_size"], 2048);
    assert_eq!(value["domain_identifier"]["revision"], "2.01");
    assert_eq!(value["implementation_identifier"]["identifier"], "IMPLVD");

    let root = &value["root"];
    assert_eq!(root["available"], true);
    assert_eq!(
        root["file_set_descriptor"]["file_set_identifier"],
        "FILESET"
    );
    assert_eq!(root["root_icb"]["logical_block"], 1);
    assert_eq!(root["file_entry"]["file_type_name"], "directory");
    assert_eq!(root["file_entry"]["uid"], 1000);
    assert_eq!(root["directory_mode"], "short_ad");
    assert_eq!(root["directory_entry_count"], 4);
    assert_eq!(root["directory_truncated"], false);
    assert_eq!(root["directory_cycle"], false);
    let entries = root["directory_entries"].as_array().unwrap();
    assert_eq!(entries[0]["name"], ".");
    assert_eq!(entries[0]["directory"], true);
    assert_eq!(entries[1]["name"], "..");
    assert_eq!(entries[1]["parent"], true);
    assert_eq!(entries[2]["name"], "HELLO.TXT");
    assert_eq!(entries[2]["directory"], false);
    assert_eq!(entries[2]["icb"]["logical_block"], 3);
    assert_eq!(entries[3]["name"], "SUBDIR");
    assert_eq!(entries[3]["directory"], true);
    assert_eq!(entries[3]["icb"]["logical_block"], 4);
}

#[test]
fn udf_tag_location_and_checksum_validation_rejects_corruption() {
    let image = build_udf("OLDVOL", "OLDLV", "normal");

    let mut bad_checksum = image.clone();
    let pvd = VDS_START * UDF_SECTOR_SIZE;
    bad_checksum[pvd + 4] ^= 0xff;
    assert!(parse_udf(&bad_checksum).is_err());

    let mut bad_location = image.clone();
    let anchor = 256 * UDF_SECTOR_SIZE;
    put_u32_le(&mut bad_location, anchor + 12, 255);
    assert!(parse_udf(&bad_location).is_err());

    let mut bad_lvd_block_size = image.clone();
    let lvd = (VDS_START + 2) * UDF_SECTOR_SIZE;
    put_u32_le(&mut bad_lvd_block_size, lvd + 212, 1000);
    assert!(parse_udf(&bad_lvd_block_size).is_err());

    let mut bad_map_table = image.clone();
    put_u32_le(&mut bad_map_table, lvd + 264, 5000);
    assert!(parse_udf(&bad_map_table).is_err());

    let mut missing_terminator = image.clone();
    let td = (VDS_START + 5) * UDF_SECTOR_SIZE;
    missing_terminator[td..td + UDF_SECTOR_SIZE].fill(0);
    assert!(parse_udf(&missing_terminator).is_err());

    let truncated = &image[..200 * UDF_SECTOR_SIZE];
    assert!(parse_udf(truncated).is_err());
    assert!(!is_udf_volume(&[0u8; 64]));
}

#[test]
fn udf_root_extent_cycle_and_truncation_are_bounded() {
    let image = build_udf("OLDVOL", "OLDLV", "cycle");
    let value = parse_udf(&image).unwrap();
    let root = &value["root"];
    assert_eq!(root["available"], true);
    assert_eq!(root["directory_cycle"], true);
    assert_eq!(root["directory_truncated"], true);
    assert_eq!(root["directory_entry_count"], 1);
    assert_eq!(root["directory_entries"][0]["name"], "A");

    let mut missing_root_data = image.clone();
    let root_block = (PARTITION_START + 1) * UDF_SECTOR_SIZE;
    put_u32_le(&mut missing_root_data, root_block + 176, 0);
    let value = parse_udf(&missing_root_data).unwrap();
    assert_eq!(value["root"]["directory_truncated"], true);
}

#[test]
fn udf_falls_back_when_anchor_is_missing_but_detection_uses_vrs() {
    let image = build_udf("OLDVOL", "OLDLV", "normal");
    let mut no_anchor = image.clone();
    let anchor = 256 * UDF_SECTOR_SIZE;
    no_anchor[anchor..anchor + UDF_SECTOR_SIZE].fill(0);
    assert!(is_udf_volume(&no_anchor));
    assert!(parse_udf(&no_anchor).is_err());
}

#[test]
fn udf_survives_generic_malformed_corpus() {
    let seed = build_udf("VOL", "LV", "normal");
    malicious::audit_parser("udf", &seed, &[], parse_udf);
}

const TREE_PARTITION_START: usize = 263;
const TREE_TOTAL_SECTORS: usize = 282;

fn write_tree_file_entry(
    image: &mut [u8],
    sector: usize,
    location: u32,
    file_type: u8,
    information_length: u64,
    data_logical_block: u32,
    data_length: u32,
) {
    let base = sector * UDF_SECTOR_SIZE;
    let block = &mut image[base..base + UDF_SECTOR_SIZE];
    put_u16_le(block, 20, 4);
    put_u16_le(block, 24, 1);
    block[27] = file_type;
    put_u16_le(block, 34, 0); // short_ad
    put_u32_le(block, 36, 1000);
    put_u32_le(block, 40, 1000);
    put_u32_le(block, 44, 0o755);
    put_u16_le(block, 48, 1);
    put_u64_le(block, 56, information_length);
    put_u64_le(block, 64, 1);
    write_timestamp(&mut block[72..84]);
    write_timestamp(&mut block[84..96]);
    write_timestamp(&mut block[96..108]);
    write_regid(&mut block[128..160], "FEIMPL", &[0u8; 8]);
    put_u64_le(block, 160, u64::from(location) + 0x100);
    put_u32_le(block, 168, 0);
    put_u32_le(block, 172, 8);
    put_u32_le(block, 176, data_length & 0x3fff_ffff);
    put_u32_le(block, 180, data_logical_block);
    seal_tag(block, TAG_IDENT_FE, location);
}

fn build_udf_tree() -> Vec<u8> {
    let mut image = vec![0u8; TREE_TOTAL_SECTORS * UDF_SECTOR_SIZE];
    for (sector, ident) in [
        (16usize, b"BEA01"),
        (17usize, b"NSR03"),
        (18usize, b"TEA01"),
    ] {
        let base = sector * UDF_SECTOR_SIZE;
        image[base + 1..base + 6].copy_from_slice(ident);
        image[base + 6] = 1;
    }
    // Anchor at sector 256 with a four-sector descriptor sequence.
    {
        let base = 256 * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u32_le(block, 16, (4 * UDF_SECTOR_SIZE) as u32);
        put_u32_le(block, 20, VDS_START as u32);
        put_u32_le(block, 24, 0);
        put_u32_le(block, 28, 0);
        seal_tag(block, TAG_IDENT_AVDP, 256);
    }
    // PVD.
    {
        let base = VDS_START * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u32_le(block, 16, 1);
        put_u32_le(block, 20, 0);
        write_dstring(&mut block[24..56], "TREEVOL");
        put_u16_le(block, 56, 1);
        put_u16_le(block, 58, 1);
        put_u16_le(block, 60, 2);
        put_u16_le(block, 62, 2);
        put_u32_le(block, 64, 1);
        put_u32_le(block, 68, 1);
        write_dstring(&mut block[72..200], "VOLSET");
        write_charspec(&mut block[200..264]);
        write_charspec(&mut block[264..328]);
        write_regid(&mut block[344..376], "APP", &[0u8; 8]);
        write_timestamp(&mut block[376..388]);
        write_regid(&mut block[388..420], "IMPL", &[0u8; 8]);
        put_u16_le(block, 488, 1);
        seal_tag(block, TAG_IDENT_PVD, VDS_START as u32);
    }
    // Partition Descriptor.
    {
        let base = (VDS_START + 1) * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u32_le(block, 16, 2);
        put_u16_le(block, 20, 1);
        put_u16_le(block, 22, 0);
        write_regid(&mut block[24..56], "+NSR03", &[0u8; 8]);
        put_u32_le(block, 184, 3);
        put_u32_le(block, 188, TREE_PARTITION_START as u32);
        put_u32_le(block, 192, 16);
        write_regid(&mut block[196..228], "PARTIMPL", &[0u8; 8]);
        seal_tag(block, TAG_IDENT_PD, (VDS_START + 1) as u32);
    }
    // Logical Volume Descriptor.
    {
        let base = (VDS_START + 2) * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        put_u32_le(block, 16, 3);
        write_charspec(&mut block[20..84]);
        write_dstring(&mut block[84..212], "TREELV");
        put_u32_le(block, 212, 2048);
        let mut domain_suffix = [0u8; 8];
        put_u16_le(&mut domain_suffix, 0, 0x0201);
        write_regid(&mut block[216..248], "*OSTA UDF Compliant", &domain_suffix);
        write_long_ad(&mut block[248..264], 2048, 0, 0);
        put_u32_le(block, 264, 6);
        put_u32_le(block, 268, 1);
        write_regid(&mut block[272..304], "IMPLVD", &[0u8; 8]);
        block[440..446].copy_from_slice(&[1, 6, 1, 0, 0, 0]);
        seal_tag(block, TAG_IDENT_LVD, (VDS_START + 2) as u32);
    }
    // Terminating Descriptor.
    {
        let base = (VDS_START + 3) * UDF_SECTOR_SIZE;
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        seal_tag(block, TAG_IDENT_TD, (VDS_START + 3) as u32);
    }

    let root_directory = [
        build_fid(".", 0x02, 1),
        build_fid("..", 0x0a, 1),
        build_fid("HELLO.TXT", 0x00, 3),
        build_fid("SUBDIR", 0x02, 4),
    ]
    .concat();
    let sub_directory = [
        build_fid("CHILD.BIN", 0x00, 7),
        build_fid("NESTED", 0x02, 8),
    ]
    .concat();
    let nested_directory = build_fid("LEAF.TXT", 0x00, 11);

    let base = TREE_PARTITION_START * UDF_SECTOR_SIZE;
    // File Set Descriptor at logical block 0.
    {
        let block = &mut image[base..base + UDF_SECTOR_SIZE];
        write_timestamp(&mut block[16..28]);
        put_u16_le(block, 28, 2);
        put_u16_le(block, 30, 2);
        put_u32_le(block, 40, 1);
        put_u32_le(block, 44, 0);
        write_dstring(&mut block[112..240], "TREELV");
        write_dstring(&mut block[304..336], "TREEFS");
        write_long_ad(&mut block[400..416], 2048, 1, 0);
        let mut domain_suffix = [0u8; 8];
        put_u16_le(&mut domain_suffix, 0, 0x0201);
        write_regid(&mut block[416..448], "*OSTA UDF Compliant", &domain_suffix);
        seal_tag(block, TAG_IDENT_FSD, 0);
    }
    write_tree_file_entry(
        &mut image,
        TREE_PARTITION_START + 1,
        1,
        4,
        root_directory.len() as u64,
        2,
        root_directory.len() as u32,
    );
    let root_data = (TREE_PARTITION_START + 2) * UDF_SECTOR_SIZE;
    image[root_data..root_data + root_directory.len()].copy_from_slice(&root_directory);
    write_tree_file_entry(&mut image, TREE_PARTITION_START + 3, 3, 5, 5, 5, 5);
    write_tree_file_entry(
        &mut image,
        TREE_PARTITION_START + 4,
        4,
        4,
        sub_directory.len() as u64,
        6,
        sub_directory.len() as u32,
    );
    let hello_data = (TREE_PARTITION_START + 5) * UDF_SECTOR_SIZE;
    image[hello_data..hello_data + 5].copy_from_slice(b"hello");
    let sub_data = (TREE_PARTITION_START + 6) * UDF_SECTOR_SIZE;
    image[sub_data..sub_data + sub_directory.len()].copy_from_slice(&sub_directory);
    write_tree_file_entry(&mut image, TREE_PARTITION_START + 7, 7, 5, 5, 9, 5);
    write_tree_file_entry(
        &mut image,
        TREE_PARTITION_START + 8,
        8,
        4,
        nested_directory.len() as u64,
        10,
        nested_directory.len() as u32,
    );
    let child_data = (TREE_PARTITION_START + 9) * UDF_SECTOR_SIZE;
    image[child_data..child_data + 5].copy_from_slice(b"child");
    let nested_data = (TREE_PARTITION_START + 10) * UDF_SECTOR_SIZE;
    image[nested_data..nested_data + nested_directory.len()].copy_from_slice(&nested_directory);
    write_tree_file_entry(&mut image, TREE_PARTITION_START + 11, 11, 5, 4, 12, 4);
    let leaf_data = (TREE_PARTITION_START + 12) * UDF_SECTOR_SIZE;
    image[leaf_data..leaf_data + 4].copy_from_slice(b"leaf");
    image
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[test]
fn udf_recursive_traversal_extracts_directory_tree_and_payload_digests() {
    let image = build_udf_tree();
    let value = parse_udf(&image).unwrap();
    assert_eq!(value["root"]["available"], true);
    assert_eq!(value["root"]["directory_entry_count"], 4);
    assert_eq!(value["root"]["directory_truncated"], false);
    assert_eq!(value["root"]["directory_cycle"], false);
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
            "HELLO.TXT",
            "SUBDIR",
            "SUBDIR/CHILD.BIN",
            "SUBDIR/NESTED",
            "SUBDIR/NESTED/LEAF.TXT",
        ]
    );
    let hello = entries
        .iter()
        .find(|entry| entry["path"] == "HELLO.TXT")
        .unwrap();
    assert_eq!(hello["sha256"], hex(&Sha256::digest(b"hello")));
    assert_eq!(hello["bytes_read"], 5);
    let child = entries
        .iter()
        .find(|entry| entry["path"] == "SUBDIR/CHILD.BIN")
        .unwrap();
    assert_eq!(child["sha256"], hex(&Sha256::digest(b"child")));
    let leaf = entries
        .iter()
        .find(|entry| entry["path"] == "SUBDIR/NESTED/LEAF.TXT")
        .unwrap();
    assert_eq!(leaf["sha256"], hex(&Sha256::digest(b"leaf")));
    let root_entries = value["root"]["directory_entries"].as_array().unwrap();
    assert_eq!(root_entries[0]["name"], ".");
    assert_eq!(root_entries[2]["path"], "HELLO.TXT");
    assert_eq!(
        root_entries[2]["payload"]["sha256"],
        hex(&Sha256::digest(b"hello"))
    );
    assert_eq!(root_entries[2]["file_entry"]["file_type_name"], "regular");
    assert_eq!(root_entries[3]["path"], "SUBDIR");
    assert_eq!(root_entries[3]["children"][0]["path"], "SUBDIR/CHILD.BIN");
    assert_eq!(
        root_entries[3]["children"][1]["children"][0]["path"],
        "SUBDIR/NESTED/LEAF.TXT"
    );
    assert_eq!(
        root_entries[3]["children"][1]["children"][0]["payload"]["preview_text"],
        "leaf"
    );
}

#[test]
fn udf_recursive_file_and_directory_cycles_are_bounded() {
    let mut image = build_udf_tree();
    // Give CHILD.BIN two short_ad extents pointing at the same data block.
    let child_fe = (TREE_PARTITION_START + 7) * UDF_SECTOR_SIZE;
    put_u64_le(&mut image, child_fe + 56, 1024);
    put_u32_le(&mut image, child_fe + 172, 16);
    put_u32_le(&mut image, child_fe + 176, 512);
    put_u32_le(&mut image, child_fe + 180, 9);
    put_u32_le(&mut image, child_fe + 184, 512);
    put_u32_le(&mut image, child_fe + 188, 9);
    let value = parse_udf(&image).unwrap();
    let child = &value["root"]["directory_entries"][3]["children"][0];
    assert_eq!(child["name"], "CHILD.BIN");
    assert_eq!(child["payload"]["cycle"], true);
    assert_eq!(child["payload"]["truncated"], true);
    assert_eq!(child["payload"]["bytes_read"], 512);
    assert_eq!(value["filesystem"]["cycle"], true);
    assert_eq!(value["filesystem"]["truncated"], true);

    let mut dir_cycle = build_udf_tree();
    let sub_data = (TREE_PARTITION_START + 6) * UDF_SECTOR_SIZE;
    let sector = &dir_cycle[sub_data..sub_data + UDF_SECTOR_SIZE];
    let nested_pos = find_bytes(sector, b"NESTED").unwrap();
    let fid_start = sub_data + nested_pos - 39;
    put_u32_le(&mut dir_cycle, fid_start + 24, 4);
    let value = parse_udf(&dir_cycle).unwrap();
    let nested = &value["root"]["directory_entries"][3]["children"][1];
    assert_eq!(nested["name"], "NESTED");
    assert_eq!(nested["directory_cycle"], true);
    assert_eq!(nested["children_truncated"], true);
    assert_eq!(nested["children"].as_array().map(Vec::len), Some(0));
    assert_eq!(value["filesystem"]["cycle"], true);
    assert_eq!(value["filesystem"]["truncated"], true);
}

#[test]
fn udf_traversal_rejects_malformed_names_and_marks_missing_icbs() {
    let mut image = build_udf_tree();
    let root_data = (TREE_PARTITION_START + 2) * UDF_SECTOR_SIZE;
    let sector = &image[root_data..root_data + UDF_SECTOR_SIZE];
    let subdir_pos = find_bytes(sector, b"SUBDIR").unwrap();
    image[root_data + subdir_pos..root_data + subdir_pos + 6].copy_from_slice(b"SU/DIR");
    let value = parse_udf(&image).unwrap();
    let root_entries = value["root"]["directory_entries"].as_array().unwrap();
    assert_eq!(root_entries[3]["path_valid"], false);
    assert_eq!(root_entries[3]["path_error"], "path_separator");
    let filesystem = &value["filesystem"];
    assert_eq!(filesystem["rejected_path_count"], 1);
    assert_eq!(filesystem["rejected_paths"][0]["name"], "SU/DIR");
    let paths: Vec<&str> = filesystem["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert_eq!(paths, vec!["HELLO.TXT"]);

    // The original normal fixture has zeroed child ICB blocks: traversal must
    // report unavailable children without changing the existing root flags.
    let normal = build_udf("OLDVOL", "OLDLV", "normal");
    let value = parse_udf(&normal).unwrap();
    assert_eq!(value["root"]["directory_truncated"], false);
    assert_eq!(value["root"]["directory_cycle"], false);
    let filesystem = &value["filesystem"];
    assert_eq!(filesystem["truncated"], true);
    let entries = filesystem["entries"].as_array().unwrap();
    let hello = entries
        .iter()
        .find(|entry| entry["path"] == "HELLO.TXT")
        .unwrap();
    assert_eq!(hello["available"], false);
    assert!(hello["error"].is_string());
    let subdir = entries
        .iter()
        .find(|entry| entry["path"] == "SUBDIR")
        .unwrap();
    assert_eq!(subdir["truncated"], true);
}
