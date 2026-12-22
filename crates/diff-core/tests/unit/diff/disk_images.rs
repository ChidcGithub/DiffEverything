//! Unit tests for disk/image container parsers, compiled as a child module.
use super::*;
use crate::model::FileKind;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;

use malicious::{FieldSpec, MalformedCase, MalformedCorpus, MalformedKind};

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

fn build_wim(image_name: &str, esd: bool, compressed_xml: bool) -> Vec<u8> {
    let xml = format!(
        "<?xml version=\"1.0\"?><WIM><IMAGE INDEX=\"1\"><DIRCOUNT>2</DIRCOUNT><FILECOUNT>3</FILECOUNT><TOTALBYTES>1234</TOTALBYTES><HARDLINKBYTES>10</HARDLINKBYTES><COMPRESSEDBYTES>99</COMPRESSEDBYTES><NAME>{image_name}</NAME><DESCRIPTION>desc</DESCRIPTION><DISPLAYNAME>Display</DISPLAYNAME><CREATIONTIME><HIGHPART>0x01d90000</HIGHPART><LOWPART>0x1234</LOWPART></CREATIONTIME><WINDOWS><ARCH>9</ARCH><PRODUCTNAME>Test Product</PRODUCTNAME><EDITIONID>TestEdition</EDITIONID><LANGUAGES><LANGUAGE>en-US</LANGUAGE><LANGUAGE>fr-FR</LANGUAGE></LANGUAGES></WINDOWS></IMAGE></WIM>"
    );
    let xml_bytes: Vec<u8> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let table_offset = 208usize;
    let table_size = 100usize;
    let xml_offset = table_offset + table_size;
    let resource_offset = xml_offset + xml_bytes.len();
    let mut bytes = vec![0u8; resource_offset + 32];
    bytes[0..8].copy_from_slice(b"MSWIM\0\0\0");
    put_u32_le(&mut bytes, 8, 208);
    put_u32_le(&mut bytes, 12, if esd { 0x0e00 } else { 0x010d00 });
    put_u32_le(
        &mut bytes,
        16,
        if esd {
            0x0000_0002 | 0x0008_0000
        } else {
            0x0000_0002 | 0x0004_0000
        },
    );
    put_u32_le(&mut bytes, 20, 32_768);
    for (index, byte) in bytes[24..40].iter_mut().enumerate() {
        *byte = 0x10 + index as u8;
    }
    put_u16_le(&mut bytes, 40, 1);
    put_u16_le(&mut bytes, 42, 1);
    put_u32_le(&mut bytes, 44, 1);
    put_wim_reshdr(
        &mut bytes,
        48,
        table_size as u64,
        0,
        table_offset as u64,
        table_size as u64,
    );
    put_wim_reshdr(
        &mut bytes,
        72,
        xml_bytes.len() as u64,
        if compressed_xml { 0x04 } else { 0 },
        xml_offset as u64,
        xml_bytes.len() as u64,
    );
    put_wim_reshdr(&mut bytes, 96, 0, 0, 0, 0);
    put_u32_le(&mut bytes, 120, 1);
    put_wim_reshdr(&mut bytes, 124, 0, 0, 0, 0);

    // Blob table entry 0: metadata/compressed resource.
    put_wim_reshdr(
        &mut bytes,
        table_offset,
        8,
        0x02 | 0x04,
        resource_offset as u64,
        16,
    );
    put_u16_le(&mut bytes, table_offset + 24, 1);
    put_u32_le(&mut bytes, table_offset + 26, 1);
    bytes[table_offset + 30..table_offset + 50].fill(0xCD);
    // Blob table entry 1: regular compressed file blob.
    let entry1 = table_offset + 50;
    put_wim_reshdr(&mut bytes, entry1, 8, 0x04, (resource_offset + 8) as u64, 8);
    put_u16_le(&mut bytes, entry1 + 24, 1);
    put_u32_le(&mut bytes, entry1 + 26, 2);
    bytes[entry1 + 30..entry1 + 50].fill(0xAB);
    bytes[xml_offset..xml_offset + xml_bytes.len()].copy_from_slice(&xml_bytes);
    bytes
}

#[test]
fn parses_wim_header_resources_and_utf16_xml() {
    let value = parse_wim(&build_wim("Test Image", false, false)).unwrap();
    assert_eq!(value["format"], "wim");
    assert_eq!(value["version"], 0x010d00);
    assert_eq!(value["compression"], "lzx");
    assert_eq!(value["esd"], false);
    assert_eq!(value["image_count"], 1);
    assert_eq!(value["boot_index"], 1);
    assert_eq!(value["guid"], "13121110-1514-1716-1819-1a1b1c1d1e1f");
    assert_eq!(value["xml"]["encoding"], "utf-16le");
    assert_eq!(value["xml"]["present"], true);
    assert_eq!(value["resources"]["entry_count"], 2);
    assert_eq!(value["resources"]["entries_truncated"], false);
    assert_eq!(value["resources"]["entries"].as_array().unwrap().len(), 2);
    assert_eq!(value["resources"]["summary"]["metadata_entries"], 1);
    assert_eq!(value["resources"]["summary"]["compressed_entries"], 2);
    assert_eq!(value["resources"]["summary"]["unique_hashes"], 2);
    assert_eq!(value["resources"]["summary"]["out_of_range_entries"], 0);
    assert_eq!(value["resources"]["entries"][0]["sha1"], "cd".repeat(20));
    assert_eq!(value["images"].as_array().unwrap().len(), 1);
    let image = &value["images"][0];
    assert_eq!(image["index"], 1);
    assert_eq!(image["name"], "Test Image");
    assert_eq!(image["directory_count"], 2);
    assert_eq!(image["file_count"], 3);
    assert_eq!(image["total_bytes"], 1234);
    assert_eq!(image["display_name"], "Display");
    assert_eq!(image["creation_time"]["high"], 0x01d90000);
    assert_eq!(image["creation_time"]["low"], 0x1234);
    assert_eq!(image["windows"]["architecture"], "9");
    assert_eq!(image["windows"]["product_name"], "Test Product");
    assert_eq!(image["windows"]["languages"], json!(["en-US", "fr-FR"]));
}

#[test]
fn parses_esd_variant_and_compressed_xml_limit() {
    let value = parse_wim(&build_wim("ESD Image", true, false)).unwrap();
    assert_eq!(value["compression"], "lzms");
    assert_eq!(value["esd"], true);
    assert_eq!(value["version"], 0x0e00);
    assert_eq!(value["images"][0]["name"], "ESD Image");

    let value = parse_wim(&build_wim("Compressed XML", false, true)).unwrap();
    assert_eq!(value["xml"]["present"], true);
    assert_eq!(value["xml"]["compressed"], true);
    assert!(
        value["xml"]["error"]
            .as_str()
            .unwrap()
            .contains("compressed")
    );
    assert!(value["images"].as_array().unwrap().is_empty());
}

#[test]
fn wim_rejects_bad_headers_and_truncated_resources() {
    assert!(parse_wim(b"not a wim").is_err());
    assert!(parse_wim(&vec![0u8; 207]).is_err());
    assert!(parse_wim(&vec![0u8; 208]).is_err());
    let mut image = build_wim("Broken", false, false);
    put_wim_reshdr(&mut image, 48, 100, 0, u64::MAX - 10, 100);
    assert!(parse_wim(&image).is_err());
}

fn vhd_footer(footer: &mut [u8], disk_type: u32, data_offset: u64, current_size: u64) {
    footer[0..8].copy_from_slice(b"conectix");
    put_u32_be(footer, 8, 2);
    put_u32_be(footer, 12, 0x0001_0000);
    put_u64_be(footer, 16, data_offset);
    put_u32_be(footer, 24, 42);
    footer[28..32].copy_from_slice(b"qemu");
    put_u32_be(footer, 32, 0x0005_0003);
    footer[36..40].copy_from_slice(b"Wi2k");
    put_u64_be(footer, 40, current_size);
    put_u64_be(footer, 48, current_size);
    put_u16_be(footer, 56, 1);
    footer[58] = 16;
    footer[59] = 63;
    put_u32_be(footer, 60, disk_type);
    for (index, byte) in footer[68..84].iter_mut().enumerate() {
        *byte = 0x20 + index as u8;
    }
    footer[84] = 0;
    let checksum = vhd_checksum(footer);
    put_u32_be(footer, 64, checksum);
}

fn build_fixed_vhd(data: &[u8]) -> Vec<u8> {
    let mut bytes = data.to_vec();
    let mut footer = [0u8; 512];
    vhd_footer(&mut footer, 2, u64::MAX, data.len() as u64);
    bytes.extend_from_slice(&footer);
    bytes
}

fn build_dynamic_vhd(parent_name: &str, bat_entry0: u32) -> Vec<u8> {
    let current_size = 1024u64;
    let mut footer = [0u8; 512];
    vhd_footer(&mut footer, 3, 512, current_size);
    let mut bytes = vec![0u8; 3584];
    bytes[0..512].copy_from_slice(&footer);
    // Dynamic header at 512.
    let header = &mut bytes[512..1536];
    header[0..8].copy_from_slice(b"cxsparse");
    put_u64_be(header, 8, u64::MAX);
    put_u64_be(header, 16, 1536);
    put_u32_be(header, 24, 0x0001_0000);
    put_u32_be(header, 28, 2);
    put_u32_be(header, 32, 1024);
    for (index, byte) in header[40..56].iter_mut().enumerate() {
        *byte = 0x40 + index as u8;
    }
    put_u32_be(header, 56, 7);
    let parent: Vec<u8> = parent_name
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    header[64..64 + parent.len()].copy_from_slice(&parent);
    // One parent locator.
    header[576..580].copy_from_slice(b"W2ru");
    put_u32_be(header, 580, 1);
    put_u32_be(header, 584, 4);
    put_u64_be(header, 592, 2048);
    let mut header_for_sum = header.to_vec();
    header_for_sum[36..40].fill(0);
    let checksum = !header_for_sum
        .iter()
        .fold(0u32, |sum, &byte| sum.wrapping_add(u32::from(byte)));
    put_u32_be(header, 36, checksum);
    // BAT at 1536 (2 entries).
    put_u32_be(&mut bytes, 1536, bat_entry0);
    put_u32_be(&mut bytes, 1540, 0xffff_ffff);
    // Allocated block at sector 4 (offset 2048): 1024-byte bitmap + 1024-byte block.
    bytes[2048..3072].fill(0xAA);
    let end = 3584 - 512;
    bytes[end..end + 512].copy_from_slice(&footer);
    bytes
}

#[test]
fn parses_fixed_and_dynamic_vhd_metadata() {
    let fixed = parse_vhd(&build_fixed_vhd(&vec![0x55; 4096])).unwrap();
    assert_eq!(fixed["format"], "vhd");
    assert_eq!(fixed["disk_type"], "fixed");
    assert_eq!(fixed["disk_type_code"], 2);
    assert_eq!(fixed["virtual_size"], 4096);
    assert_eq!(fixed["geometry"]["cylinders"], 1);
    assert_eq!(fixed["geometry"]["heads"], 16);
    assert_eq!(fixed["geometry"]["sectors_per_track"], 63);
    assert_eq!(fixed["geometry"]["total_sectors"], 1008);
    assert_eq!(fixed["creator"]["application"], "qemu");
    assert_eq!(fixed["creator"]["major"], 5);
    assert_eq!(fixed["creator"]["minor"], 3);
    assert_eq!(fixed["footer"]["at_start"], false);
    assert_eq!(fixed["footer"]["at_end"], true);
    assert_eq!(fixed["footer"]["checksum_valid"], true);
    assert_eq!(fixed["fixed"]["data_bytes"], 4096);
    assert!(fixed["dynamic"].is_null());

    let dynamic = parse_vhd(&build_dynamic_vhd("base.vhd", 4)).unwrap();
    assert_eq!(dynamic["disk_type"], "dynamic");
    assert_eq!(dynamic["footer"]["at_start"], true);
    assert_eq!(dynamic["footer"]["at_end"], true);
    assert_eq!(dynamic["footer"]["checksum_valid"], true);
    assert_eq!(dynamic["virtual_size"], 1024);
    assert_eq!(dynamic["dynamic"]["header_offset"], 512);
    assert_eq!(dynamic["dynamic"]["table_offset"], 1536);
    assert_eq!(dynamic["dynamic"]["block_size"], 1024);
    assert_eq!(dynamic["dynamic"]["max_table_entries"], 2);
    assert_eq!(dynamic["dynamic"]["bitmap_size"], 512);
    assert_eq!(dynamic["dynamic"]["checksum_valid"], true);
    assert_eq!(dynamic["dynamic"]["parent_name"], "base.vhd");
    assert_eq!(
        dynamic["dynamic"]["parent_locators"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        dynamic["dynamic"]["parent_locators"][0]["platform_code"],
        "W2ru"
    );
    assert_eq!(dynamic["dynamic"]["parent_locators"][0]["in_bounds"], true);
    assert_eq!(dynamic["dynamic"]["bat"]["allocated_blocks"], 1);
    assert_eq!(dynamic["dynamic"]["bat"]["unallocated_blocks"], 1);
    assert_eq!(dynamic["dynamic"]["bat"]["out_of_range_blocks"], 0);
}

#[test]
fn vhd_reports_checksum_mismatch_and_rejects_malformed_headers() {
    let mut image = build_fixed_vhd(&vec![0u8; 1024]);
    let footer_start = image.len() - 512;
    image[footer_start + 64] ^= 0xff;
    let value = parse_vhd(&image).unwrap();
    assert_eq!(value["footer"]["checksum_valid"], false);

    assert!(parse_vhd(b"not a vhd").is_err());
    assert!(parse_vhd(&vec![0u8; 1024]).is_err());
    let mut dynamic = build_dynamic_vhd("base.vhd", 4);
    dynamic[512..520].copy_from_slice(b"BADMAGIC");
    assert!(parse_vhd(&dynamic).is_err());
    let mut dynamic = build_dynamic_vhd("base.vhd", 4);
    put_u32_be(&mut dynamic, 1536, 0xffff_ffff);
    let value = parse_vhd(&dynamic).unwrap();
    assert_eq!(value["dynamic"]["bat"]["allocated_blocks"], 0);
}

fn seal_vhdx(buffer: &mut [u8]) {
    let checksum = vhdx_checksum(buffer).unwrap();
    put_u32_le(buffer, 4, checksum);
}

fn write_vhdx_guid(buffer: &mut [u8], offset: usize, guid: &[u8; 16]) {
    buffer[offset..offset + 16].copy_from_slice(guid);
}

fn build_vhdx(parent: Option<&str>, virtual_size: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x30_0000];
    bytes[0..8].copy_from_slice(b"vhdxfile");
    let creator: Vec<u8> = "Test VHDX"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    bytes[8..8 + creator.len()].copy_from_slice(&creator);

    for (offset, sequence, fill) in [
        (VHDX_HEADER1_OFFSET, 1u64, 0x11u8),
        (VHDX_HEADER2_OFFSET, 2u64, 0x22u8),
    ] {
        let header = &mut bytes[offset..offset + VHDX_HEADER_BYTES];
        header[0..4].copy_from_slice(b"head");
        put_u64_le(header, 8, sequence);
        header[16..32].fill(fill);
        header[32..48].fill(fill.wrapping_add(1));
        header[48..64].fill(fill.wrapping_add(2));
        put_u16_le(header, 64, 0);
        put_u16_le(header, 66, 1);
        put_u32_le(header, 68, 0x10_0000);
        put_u64_le(header, 72, 0x40_0000);
        seal_vhdx(header);
    }

    for offset in [VHDX_REGION1_OFFSET, VHDX_REGION2_OFFSET] {
        let table = &mut bytes[offset..offset + VHDX_REGION_BYTES];
        table[0..4].copy_from_slice(b"regi");
        put_u32_le(table, 8, 2);
        write_vhdx_guid(table, 16, &VHDX_BAT_GUID);
        put_u64_le(table, 32, 0x20_0000);
        put_u32_le(table, 40, 0x10_0000);
        put_u32_le(table, 44, 1);
        write_vhdx_guid(table, 48, &VHDX_METADATA_GUID);
        put_u64_le(table, 64, 0x10_0000);
        put_u32_le(table, 72, 0x10_0000);
        put_u32_le(table, 76, 1);
        seal_vhdx(table);
    }

    let metadata = &mut bytes[0x10_0000..0x20_0000];
    metadata[0..8].copy_from_slice(b"metadata");
    put_u16_le(metadata, 10, 5);
    let items: [([u8; 16], u32, u32, &[u8]); 5] = [
        (
            VHDX_FILE_PARAMETERS_GUID,
            0x200,
            8,
            &[0x00, 0x00, 0x20, 0x00, 0x03, 0, 0, 0],
        ),
        (
            VHDX_VIRTUAL_DISK_SIZE_GUID,
            0x220,
            8,
            &virtual_size.to_le_bytes(),
        ),
        (VHDX_LOGICAL_SECTOR_GUID, 0x240, 4, &512u32.to_le_bytes()),
        (VHDX_PHYSICAL_SECTOR_GUID, 0x260, 4, &4096u32.to_le_bytes()),
        (VHDX_PARENT_LOCATOR_GUID, 0x280, 32, &[0u8; 32]),
    ];
    let parent_text: Vec<u8> = parent
        .unwrap_or("")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    for (index, (guid, offset, length, data)) in items.iter().enumerate() {
        let entry_offset = 32 + index * 32;
        write_vhdx_guid(metadata, entry_offset, guid);
        put_u32_le(metadata, entry_offset + 16, *offset);
        put_u32_le(metadata, entry_offset + 20, *length);
        put_u32_le(metadata, entry_offset + 24, 0x1 | 0x2);
        let start = *offset as usize;
        if *guid == VHDX_PARENT_LOCATOR_GUID {
            let length = parent_text.len().min(*length as usize);
            metadata[start..start + length].copy_from_slice(&parent_text[..length]);
        } else {
            metadata[start..start + data.len()].copy_from_slice(data);
        }
    }

    let bat = &mut bytes[0x20_0000..0x30_0000];
    put_u64_le(bat, 0, (2u64 << 20) | 6);
    put_u64_le(bat, 8, 2);
    bytes
}

#[test]
fn parses_vhdx_headers_regions_metadata_and_bat() {
    let value = parse_vhdx(&build_vhdx(Some("parent=base.vhdx"), 0x0100_0000)).unwrap();
    assert_eq!(value["format"], "vhdx");
    assert_eq!(value["creator"], "Test VHDX");
    assert_eq!(value["headers"]["selected_sequence_number"], 2);
    assert_eq!(value["headers"]["selected_checksum_valid"], true);
    assert_eq!(value["headers"]["header1"]["checksum_valid"], true);
    assert_eq!(value["headers"]["header2"]["version"], 1);
    assert_eq!(value["region_table"]["entry_count"], 2);
    assert_eq!(value["region_table"]["checksum_valid"], true);
    let regions = value["region_table"]["entries"].as_array().unwrap();
    assert_eq!(regions[0]["name"], "bat");
    assert_eq!(regions[0]["offset"], 0x20_0000);
    assert_eq!(regions[1]["name"], "metadata");
    assert_eq!(regions[1]["offset"], 0x10_0000);
    assert_eq!(value["metadata"]["present"], true);
    assert_eq!(value["metadata"]["entry_count"], 5);
    assert_eq!(value["metadata"]["block_size"], 0x20_0000);
    assert_eq!(value["metadata"]["file_parameters_flags"], 3);
    assert_eq!(value["metadata"]["leave_blocks_allocated"], true);
    assert_eq!(value["metadata"]["has_parent"], true);
    assert_eq!(value["metadata"]["virtual_disk_size"], 0x0100_0000);
    assert_eq!(value["metadata"]["logical_sector_size"], 512);
    assert_eq!(value["metadata"]["physical_sector_size"], 4096);
    assert_eq!(value["metadata"]["parent_locator"], "parent=base.vhdx");
    assert_eq!(value["metadata"]["items"].as_array().unwrap().len(), 5);
    assert_eq!(value["bat"]["present"], true);
    assert_eq!(value["bat"]["entry_capacity"], 0x10_0000 / 8);
    assert_eq!(value["bat"]["truncated"], false);
    assert_eq!(value["bat"]["state_counts"]["fully_present"], 1);
    assert_eq!(value["bat"]["state_counts"]["zero"], 1);
    assert_eq!(value["bat"]["out_of_range_entries"], 0);
}

#[test]
fn vhdx_rejects_malformed_and_truncated_inputs() {
    assert!(parse_vhdx(b"vhdxfile").is_err());
    assert!(parse_vhdx(&vec![0u8; 0x50000]).is_err());
    let mut image = build_vhdx(None, 0);
    image[0..8].copy_from_slice(b"notvhdx!");
    assert!(parse_vhdx(&image).is_err());
    let mut image = build_vhdx(None, 0);
    put_u32_le(&mut image, 0x10_0000 + 32 + 2 * 32 + 16, 0xff_ff_ff);
    let value = parse_vhdx(&image).unwrap();
    assert!(value["metadata"]["logical_sector_size"].is_null());
    assert_eq!(value["metadata"]["items"][2]["in_bounds"], false);
    let mut image = build_vhdx(None, 0);
    put_u64_le(&mut image, 0x20_0000, (0x100u64 << 20) | 6);
    let value = parse_vhdx(&image).unwrap();
    assert_eq!(value["bat"]["out_of_range_entries"], 1);
}

fn build_vmdk_sparse(descriptor: &str) -> Vec<u8> {
    let mut bytes = vec![0u8; 3072];
    bytes[0..4].copy_from_slice(b"KDMV");
    put_u32_le(&mut bytes, 4, 1);
    put_u32_le(&mut bytes, 8, 0);
    put_u64_le(&mut bytes, 12, 4);
    put_u64_le(&mut bytes, 20, 1);
    put_u64_le(&mut bytes, 28, 1);
    put_u64_le(&mut bytes, 36, 2);
    put_u32_le(&mut bytes, 44, 4);
    put_u64_le(&mut bytes, 48, 0);
    put_u64_le(&mut bytes, 56, 3);
    put_u64_le(&mut bytes, 64, 0);
    bytes[72] = 0;
    bytes[73] = b'\n';
    bytes[74] = b' ';
    bytes[75] = b'\r';
    bytes[76] = b'\n';
    put_u16_le(&mut bytes, 77, 0);
    let desc = descriptor.as_bytes();
    bytes[512..512 + desc.len()].copy_from_slice(desc);
    // Grain directory at sector 3: one entry pointing at GT sector 4.
    put_u32_le(&mut bytes, 1536, 4);
    // Grain table at sector 4: grain 0 at sector 5, grain 1 unallocated, grain 2 zeroed.
    put_u32_le(&mut bytes, 2048, 5);
    put_u32_le(&mut bytes, 2052, 0);
    put_u32_le(&mut bytes, 2056, 1);
    put_u32_le(&mut bytes, 2060, 0);
    bytes[2560..3072].fill(0x5A);
    bytes
}

const VMDK_DESCRIPTOR: &str = "# Disk DescriptorFile\nversion=1\nCID=1234abcd\nparentCID=ffffffff\ncreateType=\"monolithicSparse\"\nRW 4 SPARSE \"disk.vmdk\"\nRW 4 FLAT \"flat.vmdk\" 10\n#DDB\nddb.geometry.cylinders = \"1\"\nddb.geometry.heads = \"16\"\nddb.geometry.sectors = \"63\"\nddb.adapterType = \"ide\"\n";

#[test]
fn parses_vmdk_sparse_descriptor_and_grain_summary() {
    let value = parse_vmdk(&build_vmdk_sparse(VMDK_DESCRIPTOR)).unwrap();
    assert_eq!(value["format"], "vmdk");
    assert_eq!(value["kind"], "sparse");
    assert_eq!(value["version"], 1);
    assert_eq!(value["capacity_sectors"], 4);
    assert_eq!(value["capacity_bytes"], 2048);
    assert_eq!(value["grain_size_sectors"], 1);
    assert_eq!(value["grain_size_bytes"], 512);
    assert_eq!(value["num_gtes_per_grain_table"], 4);
    assert_eq!(value["descriptor_offset_sectors"], 1);
    assert_eq!(value["descriptor_size_sectors"], 2);
    assert_eq!(value["descriptor"]["create_type"], "monolithicSparse");
    assert_eq!(value["descriptor"]["cid"], 0x1234_abcd);
    assert_eq!(value["descriptor"]["parent_cid"], 0xffff_ffffu32);
    assert_eq!(value["descriptor"]["geometry"]["cylinders"], 1);
    assert_eq!(value["descriptor"]["geometry"]["heads"], 16);
    assert_eq!(value["descriptor"]["geometry"]["sectors"], 63);
    assert_eq!(value["descriptor"]["adapter_type"], "ide");
    let extents = value["descriptor"]["extents"].as_array().unwrap();
    assert_eq!(extents.len(), 2);
    assert_eq!(extents[0]["type"], "SPARSE");
    assert_eq!(extents[0]["file"], "disk.vmdk");
    assert_eq!(extents[1]["type"], "FLAT");
    assert_eq!(extents[1]["offset_sectors"], 10);
    let grains = &value["grain_summary"];
    assert_eq!(grains["scanned"], true);
    assert_eq!(grains["grain_tables_total"], 1);
    assert_eq!(grains["total_grains"], 4);
    assert_eq!(grains["grain_tables_allocated"], 1);
    assert_eq!(grains["grain_table_entries_scanned"], 4);
    assert_eq!(grains["grains_allocated"], 1);
    assert_eq!(grains["grains_zeroed"], 1);
    assert_eq!(grains["grains_unallocated"], 2);
    assert_eq!(grains["grains_out_of_range"], 0);
}

#[test]
fn parses_vmdk_descriptor_only_and_cowd_headers() {
    let text = format!("# Disk DescriptorFile\n{VMDK_DESCRIPTOR}");
    let value = parse_vmdk(text.as_bytes()).unwrap();
    assert_eq!(value["kind"], "descriptor");
    assert_eq!(value["descriptor"]["create_type"], "monolithicSparse");
    assert_eq!(value["descriptor"]["extents"].as_array().unwrap().len(), 2);

    let mut cowd = vec![0u8; 44];
    cowd[0..4].copy_from_slice(b"COWD");
    put_u32_le(&mut cowd, 4, 3);
    put_u32_le(&mut cowd, 16, 128);
    put_u32_le(&mut cowd, 20, 10);
    put_u32_le(&mut cowd, 24, 2);
    put_u32_le(&mut cowd, 32, 1);
    put_u32_le(&mut cowd, 36, 16);
    let value = parse_vmdk(&cowd).unwrap();
    assert_eq!(value["kind"], "sparse_v3");
    assert_eq!(value["grain_size_sectors"], 128);
    assert_eq!(value["grain_directory_offset_sectors"], 10);
}

#[test]
fn vmdk_rejects_malformed_headers_and_descriptors() {
    assert!(parse_vmdk(b"not a vmdk").is_err());
    assert!(parse_vmdk(b"KDMV").is_err());
    let mut image = build_vmdk_sparse(VMDK_DESCRIPTOR);
    put_u64_le(&mut image, 28, u64::MAX);
    assert!(parse_vmdk(&image).is_err());
    let mut image = build_vmdk_sparse(VMDK_DESCRIPTOR);
    put_u64_le(&mut image, 4, 2);
    assert!(parse_vmdk(&image).is_err());
    let mut image = build_vmdk_sparse(VMDK_DESCRIPTOR);
    put_u64_le(&mut image, 56, 0);
    let value = parse_vmdk(&image).unwrap();
    assert_eq!(value["grain_summary"]["scanned"], false);
}

fn build_qcow2(backing: Option<&str>, version: u32) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x3000];
    bytes[0..4].copy_from_slice(b"QFI\xfb");
    put_u32_be(&mut bytes, 4, version);
    let backing = backing.unwrap_or("");
    if !backing.is_empty() {
        put_u64_be(&mut bytes, 8, 512);
        put_u32_be(&mut bytes, 16, backing.len() as u32);
        bytes[512..512 + backing.len()].copy_from_slice(backing.as_bytes());
    }
    put_u32_be(&mut bytes, 20, 9); // 512-byte clusters
    put_u64_be(&mut bytes, 24, 128 * 1024);
    put_u32_be(&mut bytes, 32, 0);
    put_u32_be(&mut bytes, 36, 4);
    put_u64_be(&mut bytes, 40, 1024);
    put_u64_be(&mut bytes, 48, 1536);
    put_u32_be(&mut bytes, 56, 1);
    put_u32_be(&mut bytes, 60, 1);
    put_u64_be(&mut bytes, 64, 2048);
    if version == 3 {
        put_u64_be(&mut bytes, 72, 0x9); // dirty + compression_type
        put_u64_be(&mut bytes, 80, 0x3); // lazy_refcounts + no_backing_file
        put_u64_be(&mut bytes, 88, 0x1); // bitmaps
        put_u32_be(&mut bytes, 96, 4);
        put_u32_be(&mut bytes, 100, 112);
        bytes[104] = 1; // zstd
    }
    // L1 table at 1024 (4 entries).
    put_u64_be(&mut bytes, 1024, (1u64 << 63) | 0x1000);
    put_u64_be(&mut bytes, 1032, 0x2000);
    put_u64_be(&mut bytes, 1040, 0);
    put_u64_be(&mut bytes, 1048, (1u64 << 63) | 0x8000);
    // Refcount table at 1536 (one 512-byte cluster = 64 entries).
    put_u64_be(&mut bytes, 1536, 0x1000);
    put_u64_be(&mut bytes, 1544, 1);
    // Snapshot table at 2048 points to snapshot header at 2304.
    put_u64_be(&mut bytes, 2048, 2304);
    let header = &mut bytes[2304..2344];
    put_u64_be(header, 0, 0x1000);
    put_u32_be(header, 8, 2);
    put_u16_be(header, 12, 3);
    put_u16_be(header, 14, 5);
    put_u32_be(header, 16, 123);
    put_u32_be(header, 20, 456);
    put_u64_be(header, 24, 789);
    put_u32_be(header, 32, 0);
    put_u32_be(header, 36, 0);
    bytes[2344..2347].copy_from_slice(b"sn1");
    bytes[2347..2352].copy_from_slice(b"snap1");
    bytes
}

#[test]
fn parses_qcow2_version3_metadata_tables_and_snapshots() {
    let value = parse_qcow2(&build_qcow2(Some("base.qcow2"), 3)).unwrap();
    assert_eq!(value["format"], "qcow2");
    assert_eq!(value["version"], 3);
    assert_eq!(value["cluster_bits"], 9);
    assert_eq!(value["cluster_size"], 512);
    assert_eq!(value["virtual_size"], 128 * 1024);
    assert_eq!(value["backing_file"], "base.qcow2");
    assert_eq!(value["backing_file_offset"], 512);
    assert_eq!(value["backing_file_size"], 10);
    assert_eq!(value["crypt_method"]["name"], "none");
    assert_eq!(value["header_length"], 112);
    assert_eq!(value["compression_type"], "zstd");
    assert_eq!(value["compression_type_code"], 1);
    assert_eq!(value["features"]["compatible"]["lazy_refcounts"], true);
    assert_eq!(value["features"]["compatible"]["no_backing_file"], true);
    assert_eq!(value["features"]["incompatible"]["dirty"], true);
    assert_eq!(value["features"]["incompatible"]["compression_type"], true);
    assert_eq!(value["features"]["autoclear"]["bitmaps"], true);
    assert_eq!(value["l1"]["entries"], 4);
    assert_eq!(value["l1"]["copied_entries"], 2);
    assert_eq!(value["l1"]["nonzero_entries"], 3);
    assert_eq!(value["l1"]["out_of_range_entries"], 1);
    assert_eq!(value["refcount"]["order"], 4);
    assert_eq!(value["refcount"]["bits"], 16);
    assert_eq!(value["refcount"]["entries_scanned"], 64);
    assert_eq!(value["refcount"]["nonzero_entries"], 2);
    assert_eq!(value["refcount"]["out_of_range_entries"], 0);
    assert_eq!(value["snapshot_count"], 1);
    let snapshot = &value["snapshots"][0];
    assert_eq!(snapshot["id"], "sn1");
    assert_eq!(snapshot["name"], "snap1");
    assert_eq!(snapshot["l1_table_offset"], 0x1000);
    assert_eq!(snapshot["l1_size"], 2);
    assert_eq!(snapshot["date_sec"], 123);
    assert_eq!(snapshot["date_nsec"], 456);
    assert_eq!(snapshot["vm_clock_nsec"], 789);
}

#[test]
fn parses_qcow2_version2_and_never_allocates_large_clusters() {
    let mut bytes = vec![0u8; 72];
    bytes[0..4].copy_from_slice(b"QFI\xfb");
    put_u32_be(&mut bytes, 4, 2);
    put_u32_be(&mut bytes, 20, 21); // 2 MiB clusters; empty disk
    let value = parse_qcow2(&bytes).unwrap();
    assert_eq!(value["version"], 2);
    assert_eq!(value["cluster_bits"], 21);
    assert_eq!(value["cluster_size"], 2 * 1024 * 1024);
    assert_eq!(value["virtual_size"], 0);
    assert_eq!(value["backing_file"], Value::Null);
    assert_eq!(value["header_length"], 72);
    assert_eq!(value["compression_type"], "zlib");
    assert_eq!(value["refcount"]["order"], 4);
    assert_eq!(value["refcount"]["bits"], 16);
    assert_eq!(value["features"]["incompatible"]["raw"], 0);
    assert_eq!(value["snapshots"], json!([]));
}

#[test]
fn qcow2_rejects_malformed_headers_and_out_of_range_tables() {
    assert!(parse_qcow2(b"not qcow").is_err());
    assert!(parse_qcow2(&[0u8; 72]).is_err());
    let mut image = build_qcow2(None, 1);
    assert!(parse_qcow2(&image).is_err());
    image[4..8].copy_from_slice(&2u32.to_be_bytes());
    put_u32_be(&mut image, 20, 8);
    assert!(parse_qcow2(&image).is_err());
    let mut image = build_qcow2(None, 3);
    put_u64_be(&mut image, 8, u64::MAX - 2);
    put_u32_be(&mut image, 16, 10);
    assert!(parse_qcow2(&image).is_err());
    let mut image = build_qcow2(None, 3);
    put_u32_be(&mut image, 36, 2_000_000);
    assert!(parse_qcow2(&image).is_err());
    let mut image = build_qcow2(None, 3);
    put_u64_be(&mut image, 2048, 0xffff_ffff);
    assert!(parse_qcow2(&image).is_err());
}

fn build_sparse(chunks: &[(u16, u32, Vec<u8>)], total_blocks: u32, checksum: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut header = [0u8; 28];
    put_u32_le(&mut header, 0, ANDROID_SPARSE_MAGIC);
    put_u16_le(&mut header, 4, 1);
    put_u16_le(&mut header, 6, 0);
    put_u16_le(&mut header, 8, 28);
    put_u16_le(&mut header, 10, 12);
    put_u32_le(&mut header, 12, 4096);
    put_u32_le(&mut header, 16, total_blocks);
    put_u32_le(&mut header, 20, chunks.len() as u32);
    put_u32_le(&mut header, 24, checksum);
    bytes.extend_from_slice(&header);
    for (chunk_type, chunk_blocks, payload) in chunks {
        bytes.extend_from_slice(&chunk_type.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&chunk_blocks.to_le_bytes());
        bytes.extend_from_slice(&((12 + payload.len()) as u32).to_le_bytes());
        bytes.extend_from_slice(payload);
    }
    bytes
}

#[test]
fn parses_android_sparse_chunks_without_expanding_data() {
    let raw_payload = vec![0xAAu8; 2 * 4096];
    let fill_payload = 0xDEAD_BEEFu32.to_le_bytes().to_vec();
    let crc_payload = 0x1234_5678u32.to_le_bytes().to_vec();
    let chunks = vec![
        (ANDROID_SPARSE_RAW, 2, raw_payload.clone()),
        (ANDROID_SPARSE_FILL, 1, fill_payload),
        (ANDROID_SPARSE_DONT_CARE, 4, Vec::new()),
        (ANDROID_SPARSE_CRC32, 0, crc_payload),
    ];
    let value = parse_android_sparse(&build_sparse(&chunks, 7, 0)).unwrap();
    assert_eq!(value["format"], "android-sparse");
    assert_eq!(value["major_version"], 1);
    assert_eq!(value["minor_version"], 0);
    assert_eq!(value["block_size"], 4096);
    assert_eq!(value["total_blocks"], 7);
    assert_eq!(value["total_chunks"], 4);
    assert_eq!(value["trailing_bytes"], 0);
    assert_eq!(value["checksum_valid"], Value::Null);
    assert_eq!(value["summary"]["raw_chunks"], 1);
    assert_eq!(value["summary"]["fill_chunks"], 1);
    assert_eq!(value["summary"]["dont_care_chunks"], 1);
    assert_eq!(value["summary"]["crc32_chunks"], 1);
    assert_eq!(value["summary"]["raw_blocks"], 2);
    assert_eq!(value["summary"]["fill_blocks"], 1);
    assert_eq!(value["summary"]["dont_care_blocks"], 4);
    assert_eq!(value["summary"]["output_blocks"], 7);
    assert_eq!(value["summary"]["expanded_bytes"], 7 * 4096);
    assert_eq!(value["summary"]["expanded_digest_bytes"], 7 * 4096);
    assert_eq!(value["summary"]["digest_truncated"], false);
    assert_eq!(value["summary"]["fill_values"]["0xdeadbeef"], 1);
    let reported = value["chunks"].as_array().unwrap();
    assert_eq!(reported.len(), 4);
    assert_eq!(reported[0]["type"], "raw");
    assert_eq!(reported[0]["sha256"], sha256_hex(&raw_payload));
    assert_eq!(reported[1]["type"], "fill");
    assert_eq!(reported[1]["fill_value"], "0xdeadbeef");
    assert_eq!(reported[2]["type"], "dont_care");
    assert_eq!(reported[3]["type"], "crc32");
    assert_eq!(reported[3]["crc32"], "0x12345678");
    assert_eq!(value["chunks_truncated"], false);

    let payload = vec![1u8; 4096];
    let expected_crc = !crc32_ieee_feed(0xffff_ffff, &payload);
    let chunks = vec![(ANDROID_SPARSE_RAW, 1, payload)];
    let value = parse_android_sparse(&build_sparse(&chunks, 1, expected_crc)).unwrap();
    assert_eq!(value["checksum_valid"], true);
    let value = parse_android_sparse(&build_sparse(&chunks, 1, expected_crc ^ 1)).unwrap();
    assert_eq!(value["checksum_valid"], false);
}

#[test]
fn android_sparse_bounds_expanded_digest_and_rejects_malformed_chunks() {
    let chunks = vec![(ANDROID_SPARSE_DONT_CARE, 3_000_000, Vec::new())];
    let value = parse_android_sparse(&build_sparse(&chunks, 3_000_000, 0)).unwrap();
    assert_eq!(value["summary"]["digest_truncated"], true);
    assert_eq!(
        value["summary"]["expanded_digest_bytes"],
        MAX_SPARSE_EXPANDED_DIGEST_BYTES
    );
    assert_eq!(value["summary"]["expanded_bytes"], 3_000_000u64 * 4096);

    assert!(parse_android_sparse(b"not sparse").is_err());
    let chunks = vec![(ANDROID_SPARSE_RAW, 1, vec![0u8; 16])];
    assert!(parse_android_sparse(&build_sparse(&chunks, 1, 0)).is_err());
    let chunks = vec![(0x1234, 0, Vec::new())];
    assert!(parse_android_sparse(&build_sparse(&chunks, 0, 0)).is_err());
    let chunks = vec![(ANDROID_SPARSE_DONT_CARE, 1, Vec::new())];
    assert!(parse_android_sparse(&build_sparse(&chunks, 2, 0)).is_err());
    let mut truncated = build_sparse(&chunks, 1, 0);
    truncated.truncate(truncated.len() - 1);
    assert!(parse_android_sparse(&truncated).is_err());
}

fn write_erofs_dir_block(block: &mut [u8]) {
    let entries: [(&str, u64, u8); 3] = [(".", 0, 2), ("..", 0, 2), ("hello.txt", 42, 1)];
    let mut name_offset = 36usize;
    let mut name_positions = Vec::new();
    for (name, _, _) in entries {
        name_positions.push(name_offset);
        name_offset += name.len();
    }
    for (index, ((name, nid, file_type), nameoff)) in
        entries.iter().zip(name_positions.iter()).enumerate()
    {
        let offset = index * 12;
        put_u64_le(block, offset, *nid);
        put_u16_le(block, offset + 8, *nameoff as u16);
        block[offset + 10] = *file_type;
        let start = *nameoff;
        block[start..start + name.len()].copy_from_slice(name.as_bytes());
    }
}

fn erofs_superblock(bytes: &mut [u8], root_nid: u64, meta_blkaddr: u32) {
    let sb = &mut bytes[1024..1024 + 128];
    sb[0..4].copy_from_slice(b"\xe2\xe1\xf5\xe0");
    put_u32_le(sb, 4, 0);
    put_u32_le(sb, 8, 0x2);
    sb[12] = 12;
    sb[13] = 0;
    put_u16_le(sb, 14, root_nid as u16);
    put_u64_le(sb, 16, 3);
    put_u64_le(sb, 24, 1000);
    put_u32_le(sb, 32, 42);
    put_u32_le(sb, 36, 4);
    put_u32_le(sb, 40, meta_blkaddr);
    put_u32_le(sb, 44, 0);
    for (index, byte) in sb[48..64].iter_mut().enumerate() {
        *byte = index as u8;
    }
    sb[64..71].copy_from_slice(b"testvol");
    put_u32_le(sb, 80, 0);
    sb[90] = 0;
    put_u32_le(sb, 108, 123);
}

fn write_erofs_compact_root(
    bytes: &mut [u8],
    inode_offset: usize,
    datalayout: u8,
    size: u32,
    start_block: u32,
) {
    let inode = &mut bytes[inode_offset..inode_offset + 32];
    put_u16_le(inode, 0, u16::from(datalayout) << 1);
    put_u16_le(inode, 2, 0);
    put_u16_le(inode, 4, 0o040755);
    put_u16_le(inode, 6, 2);
    put_u32_le(inode, 8, size);
    put_u32_le(inode, 12, 7);
    put_u32_le(inode, 16, start_block);
    put_u32_le(inode, 20, 1);
    put_u16_le(inode, 24, 1000);
    put_u16_le(inode, 26, 1000);
}

fn build_erofs_flat_plain() -> Vec<u8> {
    let mut bytes = vec![0u8; 16384];
    erofs_superblock(&mut bytes, 0, 2);
    write_erofs_compact_root(&mut bytes, 2 * 4096, 0, 4096, 3);
    let mut block = vec![0u8; 4096];
    write_erofs_dir_block(&mut block);
    bytes[3 * 4096..4 * 4096].copy_from_slice(&block);
    bytes
}

fn build_erofs_flat_inline() -> Vec<u8> {
    let mut bytes = vec![0u8; 16384];
    erofs_superblock(&mut bytes, 1, 2);
    let inode_offset = 2 * 4096 + 32;
    write_erofs_compact_root(&mut bytes, inode_offset, 2, 48, 0);
    let mut dir_data = vec![0u8; 48];
    write_erofs_dir_block(&mut dir_data);
    let inline_offset = inode_offset + 32;
    bytes[inline_offset..inline_offset + 48].copy_from_slice(&dir_data);
    bytes
}

fn build_erofs_extended() -> Vec<u8> {
    let mut bytes = build_erofs_flat_plain();
    let inode = &mut bytes[2 * 4096..2 * 4096 + 64];
    put_u16_le(inode, 0, 1); // extended layout, flat plain
    put_u16_le(inode, 2, 0);
    put_u16_le(inode, 4, 0o040755);
    put_u16_le(inode, 6, 0); // startblk_hi = 0
    put_u64_le(inode, 8, 4096);
    put_u32_le(inode, 16, 3);
    put_u32_le(inode, 20, 2);
    put_u32_le(inode, 24, 2000);
    put_u32_le(inode, 28, 3000);
    put_u64_le(inode, 32, 123_456);
    put_u32_le(inode, 40, 999);
    put_u32_le(inode, 44, 2);
    bytes
}

#[test]
fn parses_erofs_superblock_root_inode_and_directory_entries() {
    let value = parse_erofs(&build_erofs_flat_plain()).unwrap();
    assert_eq!(value["format"], "erofs");
    assert_eq!(value["magic"], "0xe0f5e1e2");
    assert_eq!(value["version"], 1);
    assert_eq!(value["superblock"]["block_size"], 4096);
    assert_eq!(value["superblock"]["root_nid"], 0);
    assert_eq!(value["superblock"]["meta_blkaddr"], 2);
    assert_eq!(value["superblock"]["volume_name"], "testvol");
    assert_eq!(
        value["superblock"]["uuid"],
        "00010203-0405-0607-0809-0a0b0c0d0e0f"
    );
    assert_eq!(
        value["superblock"]["feature_compat"]["names"],
        json!(["mtime"])
    );
    assert_eq!(value["root_inode"]["type"], "directory");
    assert_eq!(value["root_inode"]["mode"], "0755");
    assert_eq!(value["root_inode"]["uid"], 1000);
    assert_eq!(value["root_inode"]["gid"], 1000);
    assert_eq!(value["root_inode"]["nlink"], 2);
    assert_eq!(value["root_inode"]["size"], 4096);
    assert_eq!(value["root_inode"]["datalayout"], "flat_plain");
    assert_eq!(value["root_inode"]["start_block"], 3);
    assert_eq!(value["root_inode"]["mtime"], 1007);
    let directory = &value["root_directory"];
    assert_eq!(directory["supported"], true);
    assert_eq!(directory["block_size"], 4096);
    assert_eq!(directory["entry_count"], 3);
    assert_eq!(directory["truncated"], false);
    let entries = directory["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["name"], ".");
    assert_eq!(entries[1]["name"], "..");
    assert_eq!(entries[2]["name"], "hello.txt");
    assert_eq!(entries[2]["nid"], 42);
    assert_eq!(entries[2]["file_type"], "regular");
    assert_eq!(entries[2]["file_type_code"], 1);
}

#[test]
fn parses_erofs_flat_inline_and_extended_inodes() {
    let value = parse_erofs(&build_erofs_flat_inline()).unwrap();
    assert_eq!(value["superblock"]["root_nid"], 1);
    assert_eq!(value["root_inode"]["datalayout"], "flat_inline");
    assert_eq!(value["root_inode"]["size"], 48);
    let directory = &value["root_directory"];
    assert_eq!(directory["entry_count"], 3);
    let entries = directory["entries"].as_array().unwrap();
    assert_eq!(entries[0]["name"], ".");
    assert_eq!(entries[1]["name"], "..");
    assert_eq!(entries[2]["name"], "hello.txt");
    assert_eq!(entries[2]["nid"], 42);

    let value = parse_erofs(&build_erofs_extended()).unwrap();
    assert_eq!(value["root_inode"]["inode_version"], "extended");
    assert_eq!(value["root_inode"]["uid"], 2000);
    assert_eq!(value["root_inode"]["gid"], 3000);
    assert_eq!(value["root_inode"]["mtime"], 123_456);
    assert_eq!(value["root_inode"]["mtime_nsec"], 999);
    assert_eq!(value["root_inode"]["size"], 4096);
    assert_eq!(value["root_directory"]["entry_count"], 3);
}

#[test]
fn erofs_rejects_bad_magic_truncation_and_out_of_range_inode() {
    assert!(parse_erofs(b"not erofs").is_err());
    assert!(parse_erofs(&vec![0u8; 2048]).is_err());
    let mut image = build_erofs_flat_plain();
    image[1024] = 0;
    assert!(parse_erofs(&image).is_err());
    let mut image = build_erofs_flat_plain();
    put_u16_le(&mut image, 1024 + 14, 5000);
    assert!(parse_erofs(&image).is_err());
    let mut image = build_erofs_flat_plain();
    put_u32_le(&mut image, 1024 + 40, 1000);
    assert!(parse_erofs(&image).is_err());
}

#[test]
fn disk_image_parsers_survive_generic_malformed_corpus() {
    let wim = build_wim("Audit Image", false, false);
    let fields = [
        FieldSpec::le("header_size", 8, 4),
        FieldSpec::le("image_count", 44, 4),
        FieldSpec::le("blob_table_size", 48, 8),
        FieldSpec::le("blob_table_offset", 56, 8),
        FieldSpec::le("xml_size", 72, 8),
        FieldSpec::le("xml_offset", 80, 8),
    ];
    malicious::audit_parser("wim", &wim, &fields, parse_wim);

    let fixed_vhd = build_fixed_vhd(&vec![0x55; 4096]);
    let footer = fixed_vhd.len() - 512;
    let fields = [
        FieldSpec::be("footer.data_offset", footer + 16, 8),
        FieldSpec::be("footer.current_size", footer + 48, 8),
        FieldSpec::be("footer.disk_type", footer + 60, 4),
        FieldSpec::be("footer.checksum", footer + 64, 4),
    ];
    malicious::audit_parser("vhd-fixed", &fixed_vhd, &fields, parse_vhd);

    let dynamic_vhd = build_dynamic_vhd("base.vhd", 4);
    let fields = [
        FieldSpec::be("footer.data_offset", 16, 8),
        FieldSpec::be("footer.current_size", 48, 8),
        FieldSpec::be("footer.checksum", 64, 4),
        FieldSpec::be("dynamic.table_offset", 512 + 16, 8),
        FieldSpec::be("dynamic.max_table_entries", 512 + 28, 4),
        FieldSpec::be("dynamic.block_size", 512 + 32, 4),
        FieldSpec::be("dynamic.checksum", 512 + 36, 4),
    ];
    malicious::audit_parser("vhd-dynamic", &dynamic_vhd, &fields, parse_vhd);

    // VHDX fixtures are ~3 MiB due to fixed header/region offsets; exercise
    // targeted header/region/metadata/BAT corruptions without copying the
    // whole fixture for every generic boundary value.
    let vhdx = build_vhdx(Some("parent=base.vhdx"), 0x0100_0000);
    malicious::assert_valid_parses("vhdx", &vhdx, parse_vhdx);
    for (label, offset, value) in [
        ("header sequence", 0x1_0008usize, vec![0xffu8; 8]),
        ("header log length", 0x1_0044usize, vec![0xffu8; 4]),
        ("region entry count", 0x3_0008usize, vec![0xffu8; 4]),
        ("metadata entry count", 0x10_000a, vec![0xffu8; 2]),
        ("bat entry", 0x20_0000, vec![0xffu8; 8]),
    ] {
        let mut mutated = vhdx.clone();
        mutated[offset..offset + value.len()].copy_from_slice(&value);
        if let Err(panic) = malicious::invoke_parser(&parse_vhdx, &mutated) {
            panic!("vhdx {label}: parser panicked: {panic}");
        }
    }
    let mut truncated = vhdx.clone();
    truncated.truncate(520);
    assert!(parse_vhdx(&truncated).is_err());

    let vmdk = build_vmdk_sparse(VMDK_DESCRIPTOR);
    let fields = [
        FieldSpec::le("capacity", 12, 8),
        FieldSpec::le("grain_size", 20, 8),
        FieldSpec::le("descriptor_offset", 28, 8),
        FieldSpec::le("descriptor_size", 36, 8),
        FieldSpec::le("num_gtes_per_gt", 44, 4),
        FieldSpec::le("gd_offset", 56, 8),
    ];
    malicious::audit_parser("vmdk", &vmdk, &fields, parse_vmdk);

    let qcow2 = build_qcow2(Some("base.qcow2"), 3);
    let fields = [
        FieldSpec::be("backing_offset", 8, 8),
        FieldSpec::be("backing_size", 16, 4),
        FieldSpec::be("cluster_bits", 20, 4),
        FieldSpec::be("virtual_size", 24, 8),
        FieldSpec::be("l1_size", 36, 4),
        FieldSpec::be("l1_table_offset", 40, 8),
        FieldSpec::be("refcount_table_offset", 48, 8),
        FieldSpec::be("refcount_table_clusters", 56, 4),
        FieldSpec::be("nb_snapshots", 60, 4),
        FieldSpec::be("snapshots_offset", 64, 8),
    ];
    malicious::audit_parser("qcow2", &qcow2, &fields, parse_qcow2);

    let sparse = build_sparse(
        &[
            (ANDROID_SPARSE_RAW, 1, vec![0x55; 4096]),
            (
                ANDROID_SPARSE_FILL,
                1,
                0x1234_5678u32.to_le_bytes().to_vec(),
            ),
            (ANDROID_SPARSE_DONT_CARE, 1, Vec::new()),
            (ANDROID_SPARSE_CRC32, 0, 7u32.to_le_bytes().to_vec()),
        ],
        3,
        0,
    );
    let fields = [
        FieldSpec::le("file_header_size", 8, 2),
        FieldSpec::le("chunk_header_size", 10, 2),
        FieldSpec::le("block_size", 12, 4),
        FieldSpec::le("total_blocks", 16, 4),
        FieldSpec::le("total_chunks", 20, 4),
        FieldSpec::le("image_checksum", 24, 4),
    ];
    malicious::audit_parser("android-sparse", &sparse, &fields, parse_android_sparse);

    let erofs = build_erofs_flat_plain();
    let fields = [
        FieldSpec::le("superblock.blkszbits", 1024 + 12, 1),
        FieldSpec::le("superblock.sb_extslots", 1024 + 13, 1),
        FieldSpec::le("superblock.rootnid", 1024 + 14, 2),
        FieldSpec::le("superblock.blocks_lo", 1024 + 36, 4),
        FieldSpec::le("superblock.meta_blkaddr", 1024 + 40, 4),
        FieldSpec::le("superblock.feature_incompat", 1024 + 80, 4),
    ];
    malicious::audit_parser("erofs", &erofs, &fields, parse_erofs);
}

#[test]
fn disk_image_malformed_structures_and_checksums_are_rejected() {
    let wim = build_wim("Broken", false, false);
    let mut cases = MalformedCorpus::new();
    cases.add_truncation(
        MalformedKind::TruncatedHeader,
        "wim header truncated",
        &wim,
        207,
    );
    cases.add_field_values(
        &wim,
        MalformedKind::OversizedLength,
        FieldSpec::le("header_size", 8, 4),
        &[207, u32::MAX as u64, wim.len() as u64 + 1],
    );
    cases.add_field_values(
        &wim,
        MalformedKind::OversizedLength,
        FieldSpec::le("image_count", 44, 4),
        &[MAX_WIM_IMAGES as u64 + 1],
    );
    cases.add_field_values(
        &wim,
        MalformedKind::OversizedLength,
        FieldSpec::le("blob_table_size", 48, 8),
        &[u64::MAX],
    );
    cases.add_field_values(
        &wim,
        MalformedKind::CorruptedOffset,
        FieldSpec::le("xml_offset", 80, 8),
        &[u64::MAX - 4],
    );
    malicious::assert_rejected("wim", &cases.cases, parse_wim);

    let dynamic_vhd = build_dynamic_vhd("base.vhd", 4);
    let mut cases = MalformedCorpus::new();
    cases.add_truncation(
        MalformedKind::TruncatedHeader,
        "vhd footer truncated",
        &dynamic_vhd,
        511,
    );
    cases.add_field_values(
        &dynamic_vhd,
        MalformedKind::CorruptedOffset,
        FieldSpec::be("dynamic.table_offset", 512 + 16, 8),
        &[u64::MAX],
    );
    cases.add_field_values(
        &dynamic_vhd,
        MalformedKind::OversizedLength,
        FieldSpec::be("dynamic.max_table_entries", 512 + 28, 4),
        &[u64::from(MAX_VHD_BAT_ENTRIES) + 1],
    );
    cases.add_field_values(
        &dynamic_vhd,
        MalformedKind::IntegerBoundary,
        FieldSpec::be("dynamic.block_size", 512 + 32, 4),
        &[0, 513],
    );
    malicious::assert_rejected("vhd", &cases.cases, parse_vhd);

    let mut vhdx = build_vhdx(None, 0);
    for region in [VHDX_REGION1_OFFSET, VHDX_REGION2_OFFSET] {
        put_u64_le(&mut vhdx, region + 64, u64::MAX - 8);
        put_u32_le(&mut vhdx, region + 72, u32::MAX);
    }
    let cases = vec![MalformedCase::new(
        MalformedKind::OversizedLength,
        "vhdx metadata region outside file",
        vhdx,
    )];
    malicious::assert_rejected("vhdx", &cases, parse_vhdx);

    let vmdk = build_vmdk_sparse(VMDK_DESCRIPTOR);
    let mut cases = MalformedCorpus::new();
    cases.add_truncation(
        MalformedKind::TruncatedHeader,
        "vmdk sparse header truncated",
        &vmdk,
        511,
    );
    cases.add_field_values(
        &vmdk,
        MalformedKind::OversizedLength,
        FieldSpec::le("gd_offset", 56, 8),
        &[u64::MAX - 1, 1u64 << 60],
    );
    cases.add_field_values(
        &vmdk,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("num_gtes_per_gt", 44, 4),
        &[0, 1_048_577],
    );
    cases.add_field_values(
        &vmdk,
        MalformedKind::OversizedLength,
        FieldSpec::le("capacity", 12, 8),
        &[u64::MAX],
    );
    malicious::assert_rejected("vmdk", &cases.cases, parse_vmdk);

    let qcow2 = build_qcow2(Some("base.qcow2"), 3);
    let mut cases = MalformedCorpus::new();
    cases.add_truncation(
        MalformedKind::TruncatedHeader,
        "qcow2 header truncated",
        &qcow2,
        71,
    );
    cases.add_field_values(
        &qcow2,
        MalformedKind::IntegerBoundary,
        FieldSpec::be("cluster_bits", 20, 4),
        &[8, 22, u32::MAX as u64],
    );
    cases.add_field_values(
        &qcow2,
        MalformedKind::OversizedLength,
        FieldSpec::be("l1_size", 36, 4),
        &[QCOW2_MAX_L1_ENTRIES + 1],
    );
    cases.add_field_values(
        &qcow2,
        MalformedKind::CorruptedOffset,
        FieldSpec::be("l1_table_offset", 40, 8),
        &[u64::MAX],
    );
    cases.add_field_values(
        &qcow2,
        MalformedKind::OversizedLength,
        FieldSpec::be("nb_snapshots", 60, 4),
        &[u64::from(QCOW2_MAX_SNAPSHOTS) + 1],
    );
    malicious::assert_rejected("qcow2", &cases.cases, parse_qcow2);

    let sparse = build_sparse(&[(ANDROID_SPARSE_RAW, 1, vec![0x55; 4096])], 1, 0);
    let mut cases = MalformedCorpus::new();
    cases.add_truncation(
        MalformedKind::TruncatedHeader,
        "android sparse header truncated",
        &sparse,
        27,
    );
    cases.add_field_values(
        &sparse,
        MalformedKind::OversizedLength,
        FieldSpec::le("total_chunks", 20, 4),
        &[u64::from(MAX_SPARSE_CHUNKS) + 1],
    );
    cases.add_field_values(
        &sparse,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("block_size", 12, 4),
        &[0, 3, u64::from(MAX_SPARSE_BLOCK_SIZE) + 4],
    );
    cases.add_field_values(
        &sparse,
        MalformedKind::OversizedLength,
        FieldSpec::le("chunk_total_sz", 28 + 8, 4),
        &[u32::MAX as u64],
    );
    malicious::assert_rejected("android-sparse", &cases.cases, parse_android_sparse);

    let erofs = build_erofs_flat_plain();
    let mut cases = MalformedCorpus::new();
    cases.add_truncation(
        MalformedKind::TruncatedHeader,
        "erofs superblock truncated",
        &erofs,
        1151,
    );
    cases.add_field_values(
        &erofs,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("superblock.blkszbits", 1024 + 12, 1),
        &[8, 17, 255],
    );
    cases.add_field_values(
        &erofs,
        MalformedKind::CorruptedOffset,
        FieldSpec::le("superblock.meta_blkaddr", 1024 + 40, 4),
        &[u32::MAX as u64],
    );
    cases.add_field_values(
        &erofs,
        MalformedKind::CorruptedOffset,
        FieldSpec::le("superblock.rootnid", 1024 + 14, 2),
        &[u16::MAX as u64],
    );
    malicious::assert_rejected("erofs", &cases.cases, parse_erofs);

    // Checksums are surfaced as validity flags rather than parse failures.
    let mut fixed_vhd = build_fixed_vhd(&vec![0x55; 4096]);
    let footer = fixed_vhd.len() - 512;
    fixed_vhd[footer + 64] ^= 0xff;
    let value = parse_vhd(&fixed_vhd).unwrap();
    assert_eq!(value["footer"]["checksum_valid"], false);

    let mut vhdx = build_vhdx(None, 0);
    vhdx[VHDX_HEADER2_OFFSET + 4] ^= 0xff;
    vhdx[VHDX_REGION2_OFFSET + 4] ^= 0xff;
    let value = parse_vhdx(&vhdx).unwrap();
    assert_eq!(value["headers"]["header2"]["checksum_valid"], false);
    assert!(value["region_table"]["checksum_valid"].is_boolean());

    let sparse = build_sparse(&[(ANDROID_SPARSE_RAW, 1, vec![0x55; 4096])], 1, 0xdead_beef);
    let value = parse_android_sparse(&sparse).unwrap();
    assert_eq!(value["checksum_valid"], false);
}

#[test]
fn android_sparse_caps_reported_chunks_without_building_excess_maps() {
    let chunks: Vec<(u16, u32, Vec<u8>)> = (0..1030)
        .map(|_| (ANDROID_SPARSE_DONT_CARE, 1, Vec::new()))
        .collect();
    let bytes = build_sparse(&chunks, 1030, 0);
    let value = parse_android_sparse(&bytes).unwrap();
    assert_eq!(
        value["chunks"].as_array().unwrap().len(),
        MAX_SPARSE_REPORTED_CHUNKS
    );
    assert_eq!(value["chunks_truncated"], true);
    assert_eq!(value["summary"]["chunk_count"], 1030);
    assert_eq!(value["summary"]["dont_care_chunks"], 1030);
    assert_eq!(value["summary"]["output_blocks"], 1030);
}

#[test]
fn detects_disk_image_magic_and_extensions() {
    use crate::detect::detect_bytes;
    let wim = build_wim("Detect", false, false);
    assert_eq!(detect_bytes("x.wim", &wim), FileKind::Wim);
    assert_eq!(detect_bytes("unknown", b"MSWIM\0\0\0"), FileKind::Wim);
    assert_eq!(detect_bytes("image.esd", b"anything"), FileKind::Wim);
    assert_eq!(detect_bytes("unknown", b"vhdxfile"), FileKind::Vhdx);
    assert_eq!(detect_bytes("disk.vhdx", b"anything"), FileKind::Vhdx);
    assert_eq!(detect_bytes("unknown", b"conectix"), FileKind::Vhd);
    assert_eq!(detect_bytes("disk.vhd", b"anything"), FileKind::Vhd);
    assert_eq!(detect_bytes("unknown", b"KDMV"), FileKind::Vmdk);
    assert_eq!(detect_bytes("unknown", b"COWD"), FileKind::Vmdk);
    assert_eq!(detect_bytes("disk.vmdk", b"anything"), FileKind::Vmdk);
    assert_eq!(detect_bytes("unknown", b"QFI\xfb"), FileKind::Qcow2);
    assert_eq!(detect_bytes("disk.qcow2", b"anything"), FileKind::Qcow2);
    assert_eq!(
        detect_bytes("unknown", &[0x3a, 0xff, 0x26, 0xed]),
        FileKind::AndroidSparse
    );
    assert_eq!(
        detect_bytes("system.simg", b"anything"),
        FileKind::AndroidSparse
    );
    let mut erofs = vec![0u8; 1028];
    erofs[1024..1028].copy_from_slice(b"\xe2\xe1\xf5\xe0");
    assert_eq!(detect_bytes("unknown", &erofs), FileKind::Erofs);
    assert_eq!(detect_bytes("image.erofs", b"anything"), FileKind::Erofs);
    let mut dynamic_vhd = vec![0u8; 520];
    dynamic_vhd[512..520].copy_from_slice(b"cxsparse");
    assert_eq!(detect_bytes("unknown", &dynamic_vhd), FileKind::Vhd);
}
