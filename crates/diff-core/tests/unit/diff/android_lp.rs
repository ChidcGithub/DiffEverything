//! Unit tests for the bounded Android liblp dynamic-partition metadata parser.

use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;

const GEOMETRY_PRIMARY: usize = 4096;
const GEOMETRY_BACKUP: usize = 8192;
const METADATA_PRIMARY: usize = 12288;
const METADATA_SIZE: usize = 4096;
const SLOT_COUNT: u32 = 1;
const LOGICAL_BLOCK_SIZE: u32 = 4096;
const BACKUP_METADATA: usize = METADATA_PRIMARY + METADATA_SIZE * SLOT_COUNT as usize;
const IMAGE_SIZE: usize = BACKUP_METADATA + METADATA_SIZE * SLOT_COUNT as usize;

fn put_u16_le(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32_le(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64_le(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn build_geometry() -> [u8; 52] {
    let mut geometry = [0u8; 52];
    put_u32_le(&mut geometry, 0, LP_GEOMETRY_MAGIC);
    put_u32_le(&mut geometry, 4, LP_GEOMETRY_STRUCT_SIZE);
    put_u32_le(&mut geometry, 40, METADATA_SIZE as u32);
    put_u32_le(&mut geometry, 44, SLOT_COUNT);
    put_u32_le(&mut geometry, 48, LOGICAL_BLOCK_SIZE);
    let digest = Sha256::digest(geometry);
    geometry[8..40].copy_from_slice(&digest);
    geometry
}

fn write_table_descriptor(
    header: &mut [u8],
    offset: usize,
    table_offset: u32,
    num_entries: u32,
    entry_size: u32,
) {
    put_u32_le(header, offset, table_offset);
    put_u32_le(header, offset + 4, num_entries);
    put_u32_le(header, offset + 8, entry_size);
}

fn build_metadata_blob(partition_name: &str, num_sectors: u64, minor: u16) -> (Vec<u8>, usize) {
    let header_size = if minor < 2 { 128usize } else { 256usize };
    let mut tables = Vec::new();
    // One partition.
    let mut partition = [0u8; 52];
    let name_bytes = partition_name.as_bytes();
    let name_len = name_bytes.len().min(36);
    partition[..name_len].copy_from_slice(&name_bytes[..name_len]);
    put_u32_le(&mut partition, 36, 0x1); // readonly
    put_u32_le(&mut partition, 40, 0); // first extent index
    put_u32_le(&mut partition, 44, 2); // num extents
    put_u32_le(&mut partition, 48, 0); // group index
    tables.extend_from_slice(&partition);

    // Two extents: linear and zero.
    let mut extent = [0u8; 24];
    put_u64_le(&mut extent, 0, num_sectors);
    put_u32_le(&mut extent, 8, 0); // linear
    put_u64_le(&mut extent, 12, 0x1000);
    put_u32_le(&mut extent, 20, 0);
    tables.extend_from_slice(&extent);
    let mut zero_extent = [0u8; 24];
    put_u64_le(&mut zero_extent, 0, 4);
    put_u32_le(&mut zero_extent, 8, 1); // zero
    tables.extend_from_slice(&zero_extent);

    // One group.
    let mut group = [0u8; 48];
    group[..7].copy_from_slice(b"default");
    put_u32_le(&mut group, 36, 0);
    put_u64_le(&mut group, 40, 0);
    tables.extend_from_slice(&group);

    // One block device.
    let mut block_device = [0u8; 64];
    put_u64_le(&mut block_device, 0, 20_480);
    put_u32_le(&mut block_device, 8, 1_048_576);
    put_u32_le(&mut block_device, 12, 0);
    put_u64_le(&mut block_device, 16, 8 * 1024 * 1024);
    block_device[24..29].copy_from_slice(b"super");
    put_u32_le(&mut block_device, 60, 0);
    tables.extend_from_slice(&block_device);

    let mut header = vec![0u8; header_size];
    put_u32_le(&mut header, 0, LP_HEADER_MAGIC);
    put_u16_le(&mut header, 4, LP_METADATA_MAJOR_VERSION);
    put_u16_le(&mut header, 6, minor);
    put_u32_le(&mut header, 8, header_size as u32);
    put_u32_le(&mut header, 44, tables.len() as u32);
    write_table_descriptor(&mut header, 80, 0, 1, 52);
    write_table_descriptor(&mut header, 92, 52, 2, 24);
    write_table_descriptor(&mut header, 104, 100, 1, 48);
    write_table_descriptor(&mut header, 116, 148, 1, 64);
    if header_size >= 256 {
        put_u32_le(&mut header, 128, 0x1); // virtual A/B flag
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
    (blob, header_size)
}

fn seal_metadata_at(image: &mut [u8], offset: usize, header_size: usize, tables_size: usize) {
    let tables = image[offset + header_size..offset + header_size + tables_size].to_vec();
    let tables_checksum = Sha256::digest(&tables);
    let header = &mut image[offset..offset + header_size];
    header[48..80].copy_from_slice(&tables_checksum);
    let mut header_for_hash = header.to_vec();
    header_for_hash[12..44].fill(0);
    let header_checksum = Sha256::digest(&header_for_hash);
    header[12..44].copy_from_slice(&header_checksum);
}

fn build_lp(partition_name: &str, num_sectors: u64, with_backup: bool, minor: u16) -> Vec<u8> {
    let mut image = vec![0u8; IMAGE_SIZE];
    let geometry = build_geometry();
    image[GEOMETRY_PRIMARY..GEOMETRY_PRIMARY + 52].copy_from_slice(&geometry);
    image[GEOMETRY_BACKUP..GEOMETRY_BACKUP + 52].copy_from_slice(&geometry);
    let (blob, _header_size) = build_metadata_blob(partition_name, num_sectors, minor);
    image[METADATA_PRIMARY..METADATA_PRIMARY + blob.len()].copy_from_slice(&blob);
    if with_backup {
        image[BACKUP_METADATA..BACKUP_METADATA + blob.len()].copy_from_slice(&blob);
    }
    image
}

#[test]
fn android_lp_parser_reads_geometry_header_and_tables() {
    let image = build_lp("system_a", 1024, true, 2);
    assert!(is_android_lp_volume(&image));
    assert_eq!(
        &image[GEOMETRY_PRIMARY..GEOMETRY_PRIMARY + 4],
        &LP_GEOMETRY_MAGIC.to_le_bytes()
    );
    assert_eq!(
        &image[METADATA_PRIMARY..METADATA_PRIMARY + 4],
        &LP_HEADER_MAGIC.to_le_bytes()
    );

    let value = parse_android_lp(&image).unwrap();
    assert_eq!(value["format"], "android-lp");
    assert!(value["image_sha256"].is_string());
    let geometry = &value["geometry"];
    assert_eq!(geometry["source"], "primary");
    assert_eq!(geometry["metadata_max_size"], METADATA_SIZE as u32);
    assert_eq!(geometry["metadata_slot_count"], 1);
    assert_eq!(geometry["logical_block_size"], LOGICAL_BLOCK_SIZE);
    assert_eq!(geometry["primary"]["valid"], true);
    assert_eq!(geometry["primary"]["magic"], "0x616c4467");
    assert_eq!(geometry["primary"]["struct_size"], 52);
    assert_eq!(geometry["primary"]["checksum_valid"], true);
    assert_eq!(geometry["backup"]["valid"], true);

    let metadata = &value["metadata"];
    assert_eq!(metadata["selected_slot"], 0);
    assert_eq!(metadata["slot_count"], 1);
    let slot = &metadata["slots"][0];
    assert_eq!(slot["slot"], 0);
    assert_eq!(slot["primary_offset"], METADATA_PRIMARY as u64);
    assert_eq!(slot["backup_offset"], BACKUP_METADATA as u64);
    assert_eq!(slot["selected_source"], "primary");
    assert_eq!(slot["valid"], true);
    assert_eq!(slot["primary"]["valid"], true);
    assert_eq!(slot["backup"]["valid"], true);

    let header = &slot["header"];
    assert_eq!(header["magic"], "0x414c5030");
    assert_eq!(header["major_version"], 10);
    assert_eq!(header["minor_version"], 2);
    assert_eq!(header["header_size"], 256);
    assert_eq!(header["flags"], 1);
    assert_eq!(header["tables_size"], 212);
    assert_eq!(header["header_checksum_valid"], true);
    assert_eq!(header["tables_checksum_valid"], true);
    assert_eq!(header["table_descriptors"]["partitions"]["offset"], 0);
    assert_eq!(header["table_descriptors"]["partitions"]["num_entries"], 1);
    assert_eq!(header["table_descriptors"]["partitions"]["entry_size"], 52);
    assert_eq!(header["table_descriptors"]["extents"]["offset"], 52);
    assert_eq!(header["table_descriptors"]["extents"]["num_entries"], 2);
    assert_eq!(header["table_descriptors"]["extents"]["entry_size"], 24);
    assert_eq!(header["table_descriptors"]["groups"]["offset"], 100);
    assert_eq!(header["table_descriptors"]["groups"]["entry_size"], 48);
    assert_eq!(header["table_descriptors"]["block_devices"]["offset"], 148);
    assert_eq!(
        header["table_descriptors"]["block_devices"]["entry_size"],
        64
    );

    let partition = &slot["partitions"][0];
    assert_eq!(partition["name"], "system_a");
    assert_eq!(partition["attributes"], 1);
    assert_eq!(
        partition["attribute_names"],
        serde_json::json!(["readonly"])
    );
    assert_eq!(partition["first_extent_index"], 0);
    assert_eq!(partition["num_extents"], 2);
    assert_eq!(partition["group_index"], 0);

    let linear = &slot["extents"][0];
    assert_eq!(linear["num_sectors"], 1024);
    assert_eq!(linear["target_type"], 0);
    assert_eq!(linear["target_type_name"], "linear");
    assert_eq!(linear["target_data"], 0x1000);
    assert_eq!(linear["target_source"], 0);
    let zero = &slot["extents"][1];
    assert_eq!(zero["num_sectors"], 4);
    assert_eq!(zero["target_type"], 1);
    assert_eq!(zero["target_type_name"], "zero");

    let group = &slot["groups"][0];
    assert_eq!(group["name"], "default");
    assert_eq!(group["flags"], 0);
    assert_eq!(group["maximum_size"], 0);
    let device = &slot["block_devices"][0];
    assert_eq!(device["first_logical_sector"], 20_480);
    assert_eq!(device["alignment"], 1_048_576);
    assert_eq!(device["alignment_offset"], 0);
    assert_eq!(device["size"], 8 * 1024 * 1024);
    assert_eq!(device["partition_name"], "super");
    assert_eq!(value["truncated"], false);
}

#[test]
fn android_lp_version_1_0_header_is_supported() {
    let image = build_lp("vendor_a", 512, false, 0);
    let value = parse_android_lp(&image).unwrap();
    let slot = &value["metadata"]["slots"][0];
    assert_eq!(slot["header"]["header_size"], 128);
    assert_eq!(slot["header"]["minor_version"], 0);
    assert_eq!(slot["header"]["flags"], 0);
    assert_eq!(slot["partitions"][0]["name"], "vendor_a");
    assert_eq!(slot["backup"]["valid"], false);
    assert_eq!(slot["selected_source"], "primary");
}

#[test]
fn android_lp_geometry_backup_and_metadata_backup_fallbacks() {
    let image = build_lp("system_a", 1024, true, 2);

    let mut bad_primary_geometry = image.clone();
    put_u32_le(
        &mut bad_primary_geometry,
        GEOMETRY_PRIMARY + 40,
        METADATA_SIZE as u32 - 512,
    );
    let value = parse_android_lp(&bad_primary_geometry).unwrap();
    assert_eq!(value["geometry"]["source"], "backup");
    assert_eq!(value["geometry"]["primary"]["valid"], false);
    assert_eq!(value["geometry"]["backup"]["valid"], true);
    assert!(value["geometry"]["primary"]["error"].is_string());

    let mut bad_both_geometry = bad_primary_geometry.clone();
    put_u32_le(
        &mut bad_both_geometry,
        GEOMETRY_BACKUP + 40,
        METADATA_SIZE as u32 - 512,
    );
    assert!(parse_android_lp(&bad_both_geometry).is_err());
    let mut no_headers = bad_both_geometry.clone();
    no_headers[METADATA_PRIMARY..METADATA_PRIMARY + 256].fill(0);
    assert!(!is_android_lp_volume(&no_headers));

    let mut bad_primary_header = image.clone();
    bad_primary_header[METADATA_PRIMARY + 12] ^= 0xff;
    let value = parse_android_lp(&bad_primary_header).unwrap();
    assert_eq!(value["metadata"]["slots"][0]["selected_source"], "backup");
    assert_eq!(value["metadata"]["slots"][0]["primary"]["valid"], false);
    assert_eq!(value["metadata"]["slots"][0]["backup"]["valid"], true);
    assert_eq!(
        value["metadata"]["slots"][0]["header"]["offset"],
        BACKUP_METADATA as u64
    );

    let mut bad_primary_only = build_lp("system_a", 1024, false, 2);
    bad_primary_only[METADATA_PRIMARY + 12] ^= 0xff;
    assert!(parse_android_lp(&bad_primary_only).is_err());
}

#[test]
fn android_lp_rejects_bad_magic_checksums_and_semantic_ranges() {
    let image = build_lp("system_a", 1024, false, 2);

    let mut bad_magic_order = image.clone();
    let be_bytes = LP_GEOMETRY_MAGIC.to_be_bytes();
    bad_magic_order[GEOMETRY_PRIMARY..GEOMETRY_PRIMARY + 4].copy_from_slice(&be_bytes);
    bad_magic_order[GEOMETRY_BACKUP..GEOMETRY_BACKUP + 4].copy_from_slice(&be_bytes);
    assert!(parse_android_lp(&bad_magic_order).is_err());

    let mut bad_header_size = image.clone();
    put_u32_le(&mut bad_header_size, METADATA_PRIMARY + 8, 128);
    assert!(parse_android_lp(&bad_header_size).is_err());

    let mut bad_version = image.clone();
    put_u16_le(&mut bad_version, METADATA_PRIMARY + 4, 9);
    assert!(parse_android_lp(&bad_version).is_err());

    let mut bad_tables = image.clone();
    bad_tables[METADATA_PRIMARY + 256] = b'X';
    assert!(parse_android_lp(&bad_tables).is_err());

    // Extent index out of range with valid checksums.
    let mut bad_partition_range = image.clone();
    let partition_entry = METADATA_PRIMARY + 256;
    put_u32_le(&mut bad_partition_range, partition_entry + 40, 1);
    put_u32_le(&mut bad_partition_range, partition_entry + 44, 5);
    seal_metadata_at(&mut bad_partition_range, METADATA_PRIMARY, 256, 212);
    assert!(parse_android_lp(&bad_partition_range).is_err());

    // Linear extent target source outside block device table.
    let mut bad_target_source = image.clone();
    let first_extent = METADATA_PRIMARY + 256 + 52;
    put_u32_le(&mut bad_target_source, first_extent + 20, 3);
    seal_metadata_at(&mut bad_target_source, METADATA_PRIMARY, 256, 212);
    assert!(parse_android_lp(&bad_target_source).is_err());

    // Unknown target type.
    let mut bad_target_type = image.clone();
    put_u32_le(&mut bad_target_type, first_extent + 8, 7);
    seal_metadata_at(&mut bad_target_type, METADATA_PRIMARY, 256, 212);
    assert!(parse_android_lp(&bad_target_type).is_err());

    // Partition group index outside group table.
    let mut bad_group = image.clone();
    put_u32_le(&mut bad_group, partition_entry + 48, 9);
    seal_metadata_at(&mut bad_group, METADATA_PRIMARY, 256, 212);
    assert!(parse_android_lp(&bad_group).is_err());

    // Table descriptor extending past tables_size.
    let mut bad_descriptor = image.clone();
    put_u32_le(&mut bad_descriptor, METADATA_PRIMARY + 92, 9999);
    seal_metadata_at(&mut bad_descriptor, METADATA_PRIMARY, 256, 212);
    assert!(parse_android_lp(&bad_descriptor).is_err());

    assert!(parse_android_lp(&image[..12_500]).is_err());
    assert!(parse_android_lp(&image[..4_000]).is_err());
    assert!(!is_android_lp_volume(&[0u8; 4096]));

    let mut header_only_detection = image.clone();
    header_only_detection[GEOMETRY_PRIMARY..GEOMETRY_PRIMARY + 52].fill(0);
    header_only_detection[GEOMETRY_BACKUP..GEOMETRY_BACKUP + 52].fill(0);
    assert!(is_android_lp_volume(&header_only_detection));
    assert!(parse_android_lp(&header_only_detection).is_err());
}

#[test]
fn android_lp_survives_generic_malformed_corpus() {
    let seed = build_lp("system_a", 1024, true, 2);
    malicious::audit_parser("android-lp", &seed, &[], parse_android_lp);
}

#[test]
fn android_lp_summarizes_partition_extents_and_bounds() {
    let image = build_lp("system_a", 1024, true, 2);
    let value = parse_android_lp(&image).unwrap();
    let slot = &value["metadata"]["slots"][0];
    let linear = &slot["extents"][0];
    assert_eq!(linear["target_byte_start"], 4096u64 * 512);
    assert_eq!(linear["target_byte_end"], (4096u64 + 1024) * 512);
    assert_eq!(linear["within_block_device"], true);
    let zero = &slot["extents"][1];
    assert!(zero["target_byte_start"].is_null());
    assert!(zero["target_byte_end"].is_null());
    assert_eq!(zero["within_block_device"], true);
    assert_eq!(slot["payload_analysis"], "metadata_only");
    let summary = &slot["extent_summary"];
    assert_eq!(summary["extent_count"], 2);
    assert_eq!(summary["linear_extents"], 1);
    assert_eq!(summary["zero_extents"], 1);
    assert_eq!(summary["total_sectors"], 1028);
    assert_eq!(summary["total_bytes"], 1028u64 * 512);
    assert_eq!(summary["size_overflow"], false);
    assert_eq!(summary["block_device_sources"], serde_json::json!([0]));
    assert_eq!(summary["out_of_bounds_extents"], 0);
    assert_eq!(summary["min_linear_target_sector"], 4096);
    assert_eq!(summary["max_linear_end_sector"], 5120);
    let partition_summary = &slot["partitions"][0]["extent_summary"];
    assert_eq!(partition_summary["extent_count"], 2);
    assert_eq!(partition_summary["linear_extents"], 1);
    assert_eq!(partition_summary["zero_extents"], 1);
    assert_eq!(partition_summary["total_sectors"], 1028);
    assert_eq!(partition_summary["total_bytes"], 1028u64 * 512);
    assert_eq!(
        partition_summary["block_device_sources"],
        serde_json::json!([0])
    );
    assert_eq!(partition_summary["out_of_bounds_extents"], 0);
    assert_eq!(partition_summary["max_linear_end_sector"], 5120);

    let mut small_device = image.clone();
    let block_device_size = METADATA_PRIMARY + 256 + 148 + 16;
    put_u64_le(&mut small_device, block_device_size, 1024);
    seal_metadata_at(&mut small_device, METADATA_PRIMARY, 256, 212);
    let value = parse_android_lp(&small_device).unwrap();
    let slot = &value["metadata"]["slots"][0];
    assert_eq!(slot["extents"][0]["within_block_device"], false);
    assert_eq!(slot["extent_summary"]["out_of_bounds_extents"], 1);
    assert_eq!(
        slot["partitions"][0]["extent_summary"]["out_of_bounds_extents"],
        1
    );

    let mut overflow = image.clone();
    let first_extent = METADATA_PRIMARY + 256 + 52;
    put_u64_le(&mut overflow, first_extent, u64::MAX);
    seal_metadata_at(&mut overflow, METADATA_PRIMARY, 256, 212);
    let value = parse_android_lp(&overflow).unwrap();
    let slot = &value["metadata"]["slots"][0];
    assert!(slot["extents"][0]["target_byte_end"].is_null());
    assert_eq!(slot["extents"][0]["within_block_device"], false);
    assert_eq!(slot["extent_summary"]["size_overflow"], true);
    assert!(slot["extent_summary"]["total_sectors"].is_null());
    assert!(slot["extent_summary"]["total_bytes"].is_null());
    assert!(slot["partitions"][0]["extent_summary"]["total_sectors"].is_null());
}
