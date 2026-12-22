//! Unit tests for the HDF5 parser with synthesized superblocks/object headers.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;

use malicious::{FieldSpec, MalformedCorpus, MalformedKind};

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

fn datatype_fixed_payload_order(signed: bool, size: u32, big_endian: bool) -> Vec<u8> {
    let flags = u8::from(big_endian) | if signed { 0x08 } else { 0 };
    let mut data = vec![0x10u8, flags, 0, 0];
    data.extend_from_slice(&size.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&(size as u16 * 8).to_le_bytes());
    data
}

fn datatype_fixed_order(signed: bool, size: u32, big_endian: bool) -> Vec<u8> {
    message_v2(3, &datatype_fixed_payload_order(signed, size, big_endian))
}

fn datatype_float(size: u32, big_endian: bool) -> Vec<u8> {
    let mut data = vec![0x11u8, u8::from(big_endian), 0, 0];
    data.extend_from_slice(&size.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&(size as u16 * 8).to_le_bytes());
    data.extend_from_slice(&[23u8, 8, 0, 23]);
    data.extend_from_slice(&127u32.to_le_bytes());
    message_v2(3, &data)
}

fn datatype_bool_enum() -> Vec<u8> {
    let mut data = vec![0x38u8, 2, 0, 0];
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&datatype_fixed_payload_order(false, 1, false));
    data.extend_from_slice(b"FALSE\0");
    data.push(0);
    data.extend_from_slice(b"TRUE\0");
    data.push(1);
    message_v2(3, &data)
}

fn datatype_compound_v2(size: u32, members: &[(&str, u32, Vec<u8>)]) -> Vec<u8> {
    let mut data = vec![0x26u8];
    data.extend_from_slice(&(members.len() as u16).to_le_bytes());
    data.push(0);
    data.extend_from_slice(&size.to_le_bytes());
    for (name, offset, member_type) in members {
        let mut name_bytes = name.as_bytes().to_vec();
        name_bytes.push(0);
        while !name_bytes.len().is_multiple_of(8) {
            name_bytes.push(0);
        }
        data.extend_from_slice(&name_bytes);
        data.extend_from_slice(&offset.to_le_bytes());
        data.extend_from_slice(member_type);
    }
    message_v2(3, &data)
}

fn layout_compact_v3(data: &[u8]) -> Vec<u8> {
    let mut layout = vec![3u8, 0u8];
    layout.extend_from_slice(&(data.len() as u16).to_le_bytes());
    layout.extend_from_slice(data);
    message_v2(8, &layout)
}

fn layout_contiguous_v3(address: u64, size: u64) -> Vec<u8> {
    let mut layout = vec![3u8, 1u8];
    layout.extend_from_slice(&address.to_le_bytes());
    layout.extend_from_slice(&size.to_le_bytes());
    message_v2(8, &layout)
}

fn layout_chunked_v3(address: u64, chunk_dims: &[u32], element_size: u32, indexing: u8) -> Vec<u8> {
    let mut layout = vec![3u8, 2u8, chunk_dims.len() as u8];
    layout.extend_from_slice(&address.to_le_bytes());
    for dim in chunk_dims {
        layout.extend_from_slice(&dim.to_le_bytes());
    }
    layout.extend_from_slice(&element_size.to_le_bytes());
    layout.push(indexing);
    layout.extend_from_slice(&[0u8; 4]);
    message_v2(8, &layout)
}

fn filter_pipeline_v2(filters: &[(u16, &str, u16, &[u32])]) -> Vec<u8> {
    let mut data = vec![2u8, filters.len() as u8];
    for (id, name, flags, client) in filters {
        data.extend_from_slice(&id.to_le_bytes());
        data.extend_from_slice(&(name.len() as u16).to_le_bytes());
        data.extend_from_slice(&flags.to_le_bytes());
        data.extend_from_slice(&(client.len() as u16).to_le_bytes());
        data.extend_from_slice(name.as_bytes());
        for value in *client {
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    message_v2(11, &data)
}

fn file_with_dataset(messages: &[Vec<u8>], payload: Option<(u64, &[u8])>) -> Vec<u8> {
    let child_addr = 512u64;
    let child_header = object_header_v2(messages);
    let root_header = object_header_v2(&[link_info_compact(), link_message("data", child_addr)]);
    let mut total = child_addr as usize + child_header.len();
    if let Some((address, bytes)) = payload {
        total = total.max(address as usize + bytes.len());
    }
    let sb = superblock_v2(0, total as u64, 48);
    let mut file = sb;
    file.extend_from_slice(&root_header);
    file.resize(child_addr as usize, 0);
    file.extend_from_slice(&child_header);
    if let Some((address, bytes)) = payload {
        let address = address as usize;
        let end = address + bytes.len();
        if file.len() < end {
            file.resize(end, 0);
        }
        file[address..end].copy_from_slice(bytes);
    }
    file
}

fn dataset_header(value: &serde_json::Value) -> &serde_json::Value {
    &value["root_group"]["objects"][0]["object_header"]
}

#[test]
fn decodes_compact_fixed_point_dataset_values() {
    let mut raw = Vec::new();
    for value in [1i32, -2, 3] {
        raw.extend_from_slice(&value.to_le_bytes());
    }
    let file = file_with_dataset(
        &[
            dataspace_v2(&[3]),
            datatype_fixed(true, 4),
            layout_compact_v3(&raw),
        ],
        None,
    );
    let value = parse_hdf5(&file).expect("valid compact dataset");
    let header = dataset_header(&value);
    assert_eq!(header["object_type"], "dataset");
    assert_eq!(header["data_layout"]["version"], 3);
    assert_eq!(header["data_layout"]["class"], "compact");
    assert_eq!(header["data_layout"]["data_size"], 12);
    assert_eq!(header["data_layout"]["data_decoded"], true);
    let data = &header["dataset_data"];
    assert_eq!(data["layout"], "compact");
    assert_eq!(data["datatype"], "fixed_point");
    assert_eq!(data["dimensions"], serde_json::json!([3]));
    assert_eq!(data["element_count"], 3);
    assert_eq!(data["element_size"], 4);
    assert_eq!(data["byte_length"], 12);
    assert_eq!(data["decoded_count"], 3);
    assert_eq!(data["values"], serde_json::json!([1, -2, 3]));
    assert_eq!(data["data_sha256"], Value::String(sha256_hex(&raw)));
    assert!(data.get("sampled").is_none());
    assert!(data.get("truncated").is_none());
}

#[test]
fn decodes_contiguous_nd_big_endian_and_scalar_float_values() {
    let mut raw = Vec::new();
    for value in [1i16, -2, 300, -400] {
        raw.extend_from_slice(&value.to_be_bytes());
    }
    let file = file_with_dataset(
        &[
            dataspace_v2(&[2, 2]),
            datatype_fixed_order(true, 2, true),
            layout_contiguous_v3(1024, raw.len() as u64),
        ],
        Some((1024, &raw)),
    );
    let value = parse_hdf5(&file).expect("valid contiguous dataset");
    let header = dataset_header(&value);
    assert_eq!(header["data_layout"]["class"], "contiguous");
    assert_eq!(header["data_layout"]["address"], 1024);
    assert_eq!(header["data_layout"]["size"], 8);
    let data = &header["dataset_data"];
    assert_eq!(data["layout"], "contiguous");
    assert_eq!(data["dimensions"], serde_json::json!([2, 2]));
    assert_eq!(data["values"], serde_json::json!([1, -2, 300, -400]));
    assert_eq!(data["data_sha256"], Value::String(sha256_hex(&raw)));

    let scalar_file = file_with_dataset(
        &[
            dataspace_v2(&[]),
            datatype_float(4, true),
            layout_compact_v3(&2.5f32.to_be_bytes()),
        ],
        None,
    );
    let scalar_value = parse_hdf5(&scalar_file).expect("valid scalar dataset");
    let scalar = &dataset_header(&scalar_value)["dataset_data"];
    assert_eq!(scalar["rank"], 0);
    assert_eq!(scalar["dimensions"], serde_json::json!([]));
    assert_eq!(scalar["element_count"], 1);
    assert_eq!(scalar["values"], serde_json::json!([2.5]));
}

#[test]
fn decodes_string_enum_bool_and_compound_datasets() {
    let string_file = file_with_dataset(
        &[
            dataspace_v2(&[2]),
            datatype_string(),
            layout_compact_v3(b"abc\0\0\0\0\0def\0\0\0\0\0"),
        ],
        None,
    );
    let string_value = parse_hdf5(&string_file).expect("valid string dataset");
    let string_data = &dataset_header(&string_value)["dataset_data"];
    assert_eq!(string_data["values"], serde_json::json!(["abc", "def"]));

    let enum_file = file_with_dataset(
        &[
            dataspace_v2(&[3]),
            datatype_bool_enum(),
            layout_compact_v3(&[0, 1, 1]),
        ],
        None,
    );
    let enum_value = parse_hdf5(&enum_file).expect("valid enum dataset");
    let enum_header = dataset_header(&enum_value);
    assert_eq!(enum_header["datatype"]["class"], "enumerated");
    assert_eq!(enum_header["datatype"]["logical"], "bool");
    assert_eq!(enum_header["datatype"]["member_count"], 2);
    assert_eq!(enum_header["datatype"]["members"][0]["name"], "FALSE");
    assert_eq!(enum_header["datatype"]["members"][1]["name"], "TRUE");
    assert_eq!(
        enum_header["dataset_data"]["values"],
        serde_json::json!([false, true, true])
    );

    let compound_file = file_with_dataset(
        &[
            dataspace_v2(&[1]),
            datatype_compound_v2(
                8,
                &[
                    ("a", 0, datatype_fixed_payload_order(true, 4, false)),
                    ("b", 4, datatype_fixed_payload_order(false, 2, false)),
                ],
            ),
            layout_compact_v3(&[7, 0, 0, 0, 9, 0, 0, 0]),
        ],
        None,
    );
    let compound_value = parse_hdf5(&compound_file).expect("valid compound dataset");
    let compound_header = dataset_header(&compound_value);
    assert_eq!(compound_header["datatype"]["class"], "compound");
    assert_eq!(compound_header["datatype"]["member_count"], 2);
    assert_eq!(compound_header["datatype"]["members"][0]["name"], "a");
    assert_eq!(compound_header["datatype"]["members"][1]["name"], "b");
    assert_eq!(
        compound_header["dataset_data"]["values"],
        serde_json::json!([{"a": 7, "b": 9}])
    );
}

#[test]
fn samples_large_datasets_and_reports_filters_and_chunked_layout() {
    let rows = 70_000usize;
    let mut raw = Vec::with_capacity(rows * 4);
    for index in 0..rows {
        raw.extend_from_slice(&(index as i32).to_le_bytes());
    }
    let file = file_with_dataset(
        &[
            dataspace_v2(&[rows as u64]),
            datatype_fixed(true, 4),
            layout_contiguous_v3(1024, raw.len() as u64),
        ],
        Some((1024, &raw)),
    );
    let value = parse_hdf5(&file).expect("valid large dataset");
    let data = &dataset_header(&value)["dataset_data"];
    assert_eq!(data["layout"], "contiguous");
    assert_eq!(data["element_count"], rows);
    assert_eq!(data["decoded_count"], 32);
    assert_eq!(data["sampled"], true);
    assert_eq!(data["truncated"], true);
    let values = data["values"].as_array().expect("sample values");
    assert_eq!(values.len(), 32);
    assert_eq!(values[0], 0);
    assert_eq!(values[31], 31);
    assert_eq!(data["sample_statistics"]["sample_size"], 32);
    assert_eq!(data["sample_statistics"]["numeric_count"], 32);
    assert_eq!(data["sample_statistics"]["min"], 0);
    assert_eq!(data["sample_statistics"]["max"], 31);
    assert_eq!(data["sample_statistics"]["mean"], 15.5);
    assert_eq!(data["data_sha256"], Value::String(sha256_hex(&raw)));

    let filtered = file_with_dataset(
        &[
            dataspace_v2(&[2]),
            datatype_fixed(true, 4),
            layout_compact_v3(&[1, 0, 0, 0, 2, 0, 0, 0]),
            filter_pipeline_v2(&[(1, "deflate", 1, &[6]), (2, "shuffle", 0, &[])]),
        ],
        None,
    );
    let filtered_value = parse_hdf5(&filtered).expect("valid filtered dataset");
    let filters = &dataset_header(&filtered_value)["filter_pipeline"];
    assert_eq!(filters["version"], 2);
    assert_eq!(filters["count"], 2);
    assert_eq!(filters["filters"][0]["id"], 1);
    assert_eq!(filters["filters"][0]["name"], "deflate");
    assert_eq!(filters["filters"][0]["flags"], 1);
    assert_eq!(filters["filters"][0]["client_data"], serde_json::json!([6]));
    assert_eq!(filters["filters"][1]["name"], "shuffle");

    let chunked = file_with_dataset(
        &[
            dataspace_v2(&[4]),
            datatype_fixed(true, 4),
            layout_chunked_v3(2048, &[2], 4, 3),
        ],
        None,
    );
    let chunked_value = parse_hdf5(&chunked).expect("valid chunked dataset metadata");
    let chunked_header = dataset_header(&chunked_value);
    assert_eq!(chunked_header["data_layout"]["class"], "chunked");
    assert_eq!(chunked_header["data_layout"]["data_decoded"], false);
    assert_eq!(chunked_header["data_layout"]["address"], 2048);
    assert_eq!(
        chunked_header["data_layout"]["chunk_dimensions"],
        serde_json::json!([2])
    );
    assert_eq!(
        chunked_header["data_layout"]["indexing_type_name"],
        "fixed_array"
    );
    assert!(chunked_header.get("dataset_data").is_none());
}

#[test]
fn reports_truncated_dataset_ranges_and_malformed_layouts() {
    let out_of_range = file_with_dataset(
        &[
            dataspace_v2(&[4]),
            datatype_fixed(true, 4),
            layout_contiguous_v3(4096, 16),
        ],
        None,
    );
    let value = parse_hdf5(&out_of_range).expect("out-of-range dataset data degrades");
    let header = dataset_header(&value);
    assert_eq!(header["data_layout"]["address"], 4096);
    assert!(header["dataset_data"]["error"].as_str().is_some());

    let mut bad_layout = vec![3u8, 0u8];
    bad_layout.extend_from_slice(&100u16.to_le_bytes());
    bad_layout.extend_from_slice(&[1, 2, 3, 4]);
    let malformed = file_with_dataset(
        &[
            dataspace_v2(&[1]),
            datatype_fixed(true, 4),
            message_v2(8, &bad_layout),
        ],
        None,
    );
    assert!(parse_hdf5(&malformed).is_err());
}

#[test]
fn hdf5_survives_generic_malformed_corpus() {
    let raw = [1u8, 0, 0, 0, 2, 0, 0, 0];
    let seed = file_with_dataset(
        &[
            dataspace_v2(&[2]),
            datatype_fixed(true, 4),
            layout_compact_v3(&raw),
        ],
        None,
    );
    let fields = [
        FieldSpec::le("superblock.version", 8, 1),
        FieldSpec::le("superblock.offset_size", 9, 1),
        FieldSpec::le("superblock.length_size", 10, 1),
        FieldSpec::le("superblock.base_address", 12, 8),
        FieldSpec::le("superblock.superblock_extension", 20, 8),
        FieldSpec::le("superblock.eof", 28, 8),
        FieldSpec::le("superblock.root_address", 36, 8),
        FieldSpec::le("superblock.checksum", 44, 4),
        FieldSpec::le("root.object_header.chunk_size", 48 + 6, 1),
    ];
    malicious::audit_parser("hdf5", &seed, &fields, parse_hdf5);
}

#[test]
fn hdf5_rejects_duplicate_records_bad_nesting_and_oversized_messages() {
    let raw = [1u8, 0, 0, 0];
    let base_messages = [
        dataspace_v2(&[1]),
        datatype_fixed(true, 4),
        layout_compact_v3(&raw),
    ];
    let valid = file_with_dataset(&base_messages, None);
    malicious::assert_valid_parses("hdf5", &valid, parse_hdf5);

    let mut cases = MalformedCorpus::new();
    cases.add(
        MalformedKind::TruncatedHeader,
        "missing superblock",
        vec![0u8; 47],
    );
    cases.add_truncation(
        MalformedKind::TruncatedHeader,
        "superblock signature cut",
        &valid,
        7,
    );
    cases.add_truncation(
        MalformedKind::TruncatedBody,
        "last child checksum truncated",
        &valid,
        valid.len() - 1,
    );
    cases.add_field_values(
        &valid,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("superblock.version", 8, 1),
        &[4, 255],
    );
    cases.add_field_values(
        &valid,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("superblock.offset_size", 9, 1),
        &[0, 9, 255],
    );
    cases.add_field_values(
        &valid,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("superblock.length_size", 10, 1),
        &[0, 9, 255],
    );
    cases.add_field_values(
        &valid,
        MalformedKind::CorruptedOffset,
        FieldSpec::le("superblock.root_address", 36, 8),
        &[u64::MAX, 1 << 40],
    );
    cases.add_corrupt_byte(
        MalformedKind::BadChecksum,
        "superblock checksum corrupted",
        &valid,
        44,
        valid[44] ^ 0xff,
    );

    let duplicate_dataspace = file_with_dataset(
        &[
            dataspace_v2(&[1]),
            dataspace_v2(&[1]),
            datatype_fixed(true, 4),
            layout_compact_v3(&raw),
        ],
        None,
    );
    cases.add(
        MalformedKind::DuplicateRecord,
        "duplicate dataspace message",
        duplicate_dataspace,
    );
    let duplicate_datatype = file_with_dataset(
        &[
            dataspace_v2(&[1]),
            datatype_fixed(true, 4),
            datatype_fixed(true, 4),
            layout_compact_v3(&raw),
        ],
        None,
    );
    cases.add(
        MalformedKind::DuplicateRecord,
        "duplicate datatype message",
        duplicate_datatype,
    );
    let duplicate_layout = file_with_dataset(
        &[
            dataspace_v2(&[1]),
            datatype_fixed(true, 4),
            layout_compact_v3(&raw),
            layout_compact_v3(&raw),
        ],
        None,
    );
    cases.add(
        MalformedKind::DuplicateRecord,
        "duplicate data layout message",
        duplicate_layout,
    );
    let duplicate_filter = file_with_dataset(
        &[
            dataspace_v2(&[1]),
            datatype_fixed(true, 4),
            layout_compact_v3(&raw),
            filter_pipeline_v2(&[]),
            filter_pipeline_v2(&[]),
        ],
        None,
    );
    cases.add(
        MalformedKind::DuplicateRecord,
        "duplicate filter pipeline message",
        duplicate_filter,
    );

    let duplicate_compound = file_with_dataset(
        &[
            dataspace_v2(&[1]),
            datatype_compound_v2(
                8,
                &[
                    ("a", 0, datatype_fixed_payload_order(true, 4, false)),
                    ("a", 4, datatype_fixed_payload_order(false, 2, false)),
                ],
            ),
            layout_compact_v3(&[1, 0, 0, 0, 2, 0, 0, 0]),
        ],
        None,
    );
    cases.add(
        MalformedKind::DuplicateRecord,
        "duplicate compound member",
        duplicate_compound,
    );

    let malformed_filter = file_with_dataset(
        &[
            dataspace_v2(&[1]),
            datatype_fixed(true, 4),
            layout_compact_v3(&raw),
            message_v2(11, &[2, 2]),
        ],
        None,
    );
    cases.add(
        MalformedKind::CorruptCompression,
        "filter pipeline truncated",
        malformed_filter,
    );

    let mut oversized_message = valid.clone();
    let child_offset = 512usize;
    oversized_message[child_offset + 7 + 1..child_offset + 7 + 3]
        .copy_from_slice(&0xffffu16.to_le_bytes());
    cases.add(
        MalformedKind::OversizedLength,
        "object header message extends past chunk",
        oversized_message,
    );

    // Non-zero trailing bytes that look like a truncated/oversized message
    // header are rejected instead of being treated as checksum padding.
    let mut chunk = dataspace_v2(&[1]);
    chunk.extend_from_slice(&[0x01, 0x02, 0x03, 0x04]);
    let mut trailing_header = b"OHDR".to_vec();
    trailing_header.push(2);
    trailing_header.push(1); // 2-byte chunk size
    trailing_header.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
    trailing_header.extend_from_slice(&chunk);
    let checksum = checksum_lookup3(&trailing_header, 0);
    trailing_header.extend_from_slice(&checksum.to_le_bytes());
    let total = (48 + trailing_header.len()) as u64;
    let mut trailing_file = superblock_v2(0, total, 48);
    trailing_file.extend_from_slice(&trailing_header);
    cases.add(
        MalformedKind::BadNesting,
        "nonzero gap before object header checksum",
        trailing_file,
    );

    // Two continuation messages pointing at the same chunk form a cycle.
    let block = {
        let mut block = b"OCHK".to_vec();
        let checksum = checksum_lookup3(&block, 0);
        block.extend_from_slice(&checksum.to_le_bytes());
        block
    };
    let mut continuation_data = Vec::new();
    continuation_data.extend_from_slice(&512u64.to_le_bytes());
    continuation_data.extend_from_slice(&(block.len() as u64).to_le_bytes());
    let root_header = object_header_v2(&[
        message_v2(16, &continuation_data),
        message_v2(16, &continuation_data),
    ]);
    let total = 512 + block.len();
    let mut cycle_file = superblock_v2(0, total as u64, 48);
    cycle_file.extend_from_slice(&root_header);
    cycle_file.resize(512, 0);
    cycle_file.extend_from_slice(&block);
    cases.add(
        MalformedKind::CyclicReference,
        "duplicate continuation range",
        cycle_file,
    );

    malicious::assert_rejected("hdf5", &cases.cases, parse_hdf5);
}
