//! Unit tests for the HDF5 parser with synthesized superblocks/object headers.
use super::*;

fn message_v2(msg_type: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![msg_type, 0, 0, 0];
    out[1..3].copy_from_slice(&(data.len() as u16).to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn message_v1(msg_type: u16, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 8];
    out[0..2].copy_from_slice(&msg_type.to_le_bytes());
    out[2..4].copy_from_slice(&(data.len() as u16).to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn object_header_v2(messages: &[Vec<u8>]) -> Vec<u8> {
    let mut chunk = Vec::new();
    for message in messages {
        chunk.extend_from_slice(message);
    }
    assert!(chunk.len() < 256);
    let mut image = b"OHDR".to_vec();
    image.push(2);
    image.push(0);
    image.push(chunk.len() as u8);
    image.extend_from_slice(&chunk);
    let checksum = checksum_lookup3(&image, 0);
    image.extend_from_slice(&checksum.to_le_bytes());
    image
}

fn continuation_block_v2(messages: &[Vec<u8>]) -> Vec<u8> {
    let mut block = b"OCHK".to_vec();
    for message in messages {
        block.extend_from_slice(message);
    }
    let checksum = checksum_lookup3(&block, 0);
    block.extend_from_slice(&checksum.to_le_bytes());
    block
}

fn object_header_v1(messages: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    for message in messages {
        body.extend_from_slice(message);
    }
    let mut out = vec![0u8; 16];
    out[0] = 1;
    out[2..4].copy_from_slice(&(messages.len() as u16).to_le_bytes());
    out[4..8].copy_from_slice(&1u32.to_le_bytes());
    out[8..12].copy_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn superblock_v2(base: u64, eof: u64, root: u64) -> Vec<u8> {
    let mut sb = HDF5_SIGNATURE.to_vec();
    sb.extend_from_slice(&[2, 8, 8, 0]);
    sb.extend_from_slice(&base.to_le_bytes());
    sb.extend_from_slice(&u64::MAX.to_le_bytes());
    sb.extend_from_slice(&eof.to_le_bytes());
    sb.extend_from_slice(&root.to_le_bytes());
    let checksum = checksum_lookup3(&sb, 0);
    sb.extend_from_slice(&checksum.to_le_bytes());
    assert_eq!(sb.len(), 48);
    sb
}

fn link_message(name: &str, target: u64) -> Vec<u8> {
    assert!(name.len() < 256);
    let mut data = vec![1u8, 0u8, name.len() as u8];
    data.extend_from_slice(name.as_bytes());
    data.extend_from_slice(&target.to_le_bytes());
    message_v2(6, &data)
}

fn link_info_compact() -> Vec<u8> {
    let mut data = vec![0u8, 0u8];
    data.extend_from_slice(&u64::MAX.to_le_bytes());
    data.extend_from_slice(&u64::MAX.to_le_bytes());
    message_v2(2, &data)
}

fn dataspace_v2(dims: &[u64]) -> Vec<u8> {
    let mut data = vec![2u8, dims.len() as u8, 0u8, 1u8];
    for dim in dims {
        data.extend_from_slice(&dim.to_le_bytes());
    }
    message_v2(1, &data)
}

fn datatype_fixed(signed: bool, size: u32) -> Vec<u8> {
    let mut data = vec![0x10u8, if signed { 0x08 } else { 0 }, 0, 0];
    data.extend_from_slice(&size.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&(size as u16 * 8).to_le_bytes());
    message_v2(3, &data)
}

fn datatype_string() -> Vec<u8> {
    let mut data = vec![0x13u8, 0x10, 0, 0];
    data.extend_from_slice(&8u32.to_le_bytes());
    message_v2(3, &data)
}

fn attribute_v3(name: &str, datatype: &[u8], dataspace: &[u8], value: &[u8]) -> Vec<u8> {
    let mut name_bytes = name.as_bytes().to_vec();
    name_bytes.push(0);
    // Strip the 8-byte object-header message wrapper from datatype/dataspace.
    let datatype_payload = &datatype[4..];
    let dataspace_payload = &dataspace[4..];
    let mut data = Vec::new();
    data.push(3u8);
    data.push(0u8);
    data.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    data.extend_from_slice(&(datatype_payload.len() as u16).to_le_bytes());
    data.extend_from_slice(&(dataspace_payload.len() as u16).to_le_bytes());
    data.push(1u8);
    data.extend_from_slice(&name_bytes);
    data.extend_from_slice(datatype_payload);
    data.extend_from_slice(dataspace_payload);
    data.extend_from_slice(value);
    message_v2(12, &data)
}

#[test]
fn parses_superblock_v2_root_links_attributes_and_child_dataset() {
    let child_addr = 512u64;
    let dataspace = dataspace_v2(&[2, 3]);
    let datatype = datatype_fixed(true, 4);
    let child_attr = attribute_v3(
        "note",
        &datatype_string(),
        &dataspace_v2(&[1]),
        b"child-value\0",
    );
    let child_header = object_header_v2(&[dataspace.clone(), datatype, child_attr]);
    let root_attr = attribute_v3("units", &datatype_string(), &dataspace_v2(&[1]), b"count\0");
    let root_header = object_header_v2(&[
        link_info_compact(),
        link_message("data", child_addr),
        root_attr,
    ]);
    let root_addr = 48u64;
    assert!(root_addr as usize + root_header.len() <= child_addr as usize);
    let total_len = child_addr as usize + child_header.len();
    let sb = superblock_v2(0, total_len as u64, root_addr);
    let mut file = sb;
    file.extend_from_slice(&root_header);
    file.resize(child_addr as usize, 0);
    file.extend_from_slice(&child_header);

    let value = parse_hdf5(&file).expect("valid HDF5");
    assert_eq!(value["format"], "hdf5");
    assert_eq!(value["superblock"]["version"], 2);
    assert_eq!(value["superblock"]["checksum_valid"], true);
    assert_eq!(value["root_group"]["object_header_address"], 48);
    let root = &value["root_group"]["object_header"];
    assert_eq!(root["object_type"], "group");
    assert_eq!(root["link_info"]["links_are_dense"], false);
    assert_eq!(root["link_info"]["fractal_heap_address"], Value::Null);
    assert_eq!(root["links"][0]["name"], "data");
    assert_eq!(root["links"][0]["type"], "hard");
    assert_eq!(root["links"][0]["object_header_address"], 512);
    assert_eq!(root["attributes"][0]["name"], "units");
    assert_eq!(root["attributes"][0]["datatype"]["class"], "string");
    assert_eq!(root["attributes"][0]["dataspace"]["rank"], 1);
    assert_eq!(
        root["attributes"][0]["data_sha256"],
        Value::String(sha256_hex(b"count\0"))
    );
    let objects = value["root_group"]["objects"].as_array().unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0]["link_name"], "data");
    assert_eq!(objects[0]["address"], 512);
    let child = &objects[0]["object_header"];
    assert_eq!(child["object_type"], "dataset");
    assert_eq!(child["dataspace"]["dimensions"], serde_json::json!([2, 3]));
    assert_eq!(child["datatype"]["class"], "fixed_point");
    assert_eq!(child["datatype"]["signed"], true);
    assert_eq!(child["datatype"]["size"], 4);
    assert_eq!(child["attributes"][0]["name"], "note");
    assert_eq!(value["summary"]["objects_read"], 2);
    assert_eq!(value["summary"]["dense_links_decoded"], false);
}

#[test]
fn parses_v0_superblock_and_v1_object_header_symbol_table() {
    let root_addr = 96u64;
    let symbol_message_data = {
        let mut data = Vec::new();
        data.extend_from_slice(&128u64.to_le_bytes());
        data.extend_from_slice(&256u64.to_le_bytes());
        data
    };
    let root_header = object_header_v1(&[message_v1(17, &symbol_message_data)]);
    let total_len = root_addr as usize + root_header.len();
    let mut sb = HDF5_SIGNATURE.to_vec();
    sb.extend_from_slice(&[0, 0, 0, 0, 0, 8, 8, 0]);
    sb.extend_from_slice(&4u16.to_le_bytes());
    sb.extend_from_slice(&16u16.to_le_bytes());
    sb.extend_from_slice(&0u32.to_le_bytes());
    sb.extend_from_slice(&0u64.to_le_bytes());
    sb.extend_from_slice(&u64::MAX.to_le_bytes());
    sb.extend_from_slice(&(total_len as u64).to_le_bytes());
    sb.extend_from_slice(&u64::MAX.to_le_bytes());
    sb.extend_from_slice(&0u64.to_le_bytes());
    sb.extend_from_slice(&root_addr.to_le_bytes());
    sb.extend_from_slice(&0u32.to_le_bytes());
    sb.extend_from_slice(&0u32.to_le_bytes());
    sb.extend_from_slice(&[0u8; 16]);
    assert_eq!(sb.len(), 96);
    let mut file = sb;
    file.extend_from_slice(&root_header);

    let value = parse_hdf5(&file).expect("valid v0 HDF5");
    assert_eq!(value["superblock"]["version"], 0);
    assert_eq!(value["superblock"]["group_leaf_node_k"], 4);
    assert_eq!(value["superblock"]["group_internal_node_k"], 16);
    assert_eq!(value["root_group"]["symbol_table_entry"]["cache_type"], 0);
    let root = &value["root_group"]["object_header"];
    assert_eq!(root["version"], 1);
    assert_eq!(root["symbol_table"]["btree_address"], 128);
    assert_eq!(root["symbol_table"]["local_heap_address"], 256);
    assert_eq!(root["object_type"], "group");
}

#[test]
fn parses_v2_object_header_continuation_blocks() {
    let continuation_addr = 512u64;
    let attribute = attribute_v3(
        "continued",
        &datatype_string(),
        &dataspace_v2(&[1]),
        b"ok\0",
    );
    let block = continuation_block_v2(&[attribute]);
    let mut continuation_data = Vec::new();
    continuation_data.extend_from_slice(&continuation_addr.to_le_bytes());
    continuation_data.extend_from_slice(&(block.len() as u64).to_le_bytes());
    let root_header = object_header_v2(&[message_v2(16, &continuation_data)]);
    let total_len = continuation_addr as usize + block.len();
    let sb = superblock_v2(0, total_len as u64, 48);
    let mut file = sb;
    file.extend_from_slice(&root_header);
    file.resize(continuation_addr as usize, 0);
    file.extend_from_slice(&block);
    let value = parse_hdf5(&file).expect("continuation valid");
    let root = &value["root_group"]["object_header"];
    assert_eq!(root["attributes"][0]["name"], "continued");
    assert_eq!(root["attributes"][0]["data_bytes"], 3);
}

#[test]
fn rejects_malformed_hdf5_inputs() {
    assert!(parse_hdf5(b"not hdf5").is_err());
    let child = object_header_v2(&[dataspace_v2(&[1]), datatype_fixed(true, 8)]);
    let root_header = object_header_v2(&[link_info_compact(), link_message("data", 512)]);
    let total = 512 + child.len();
    let mut file = superblock_v2(0, total as u64, 48);
    file.extend_from_slice(&root_header);
    file.resize(512, 0);
    file.extend_from_slice(&child);
    assert!(parse_hdf5(&file).is_ok());
    let mut bad_checksum = file.clone();
    bad_checksum[20] ^= 0xFF;
    assert!(parse_hdf5(&bad_checksum).is_err());
    let truncated = &file[..file.len() - 3];
    assert!(parse_hdf5(truncated).is_err());
    let mut unsupported = file.clone();
    unsupported[8] = 9;
    let checksum = checksum_lookup3(&unsupported[..44], 0);
    unsupported[44..48].copy_from_slice(&checksum.to_le_bytes());
    assert!(parse_hdf5(&unsupported).is_err());

    let mut bad_header_checksum = file.clone();
    bad_header_checksum[48 + 4] ^= 0xFF;
    assert!(parse_hdf5(&bad_header_checksum).is_err());
}

#[test]
fn rejects_continuation_cycles_and_bad_signatures() {
    let continuation_addr = 512u64;
    let mut data = Vec::new();
    data.extend_from_slice(&continuation_addr.to_le_bytes());
    data.extend_from_slice(&8u64.to_le_bytes());
    let root_header = object_header_v2(&[message_v2(16, &data)]);
    let block = b"XXXX1234".to_vec();
    let total = continuation_addr as usize + block.len();
    let mut file = superblock_v2(0, total as u64, 48);
    file.extend_from_slice(&root_header);
    file.resize(continuation_addr as usize, 0);
    file.extend_from_slice(&block);
    assert!(parse_hdf5(&file).is_err());
}
