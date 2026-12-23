//! Unit tests for the Microsoft PDB/MSF parser, compiled as a child of
//! `diff::pdb`.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;

#[path = "../../support/pdb_builder.rs"]
mod builder;

use builder::{
    MSF2_MAGIC, MSF7_BLOCK_SIZE, MSF7_MAGIC, build_tpi_stream, first_stream_block, sample_msf2,
    sample_pdb,
};
use serde_json::Value;

fn parse_sample(variant: u32) -> Value {
    parse_pdb(&sample_pdb(variant)).expect("valid synthetic PDB")
}

#[test]
fn parses_msf7_container_info_dbi_tpi_ipi_and_names() {
    let bytes = sample_pdb(0);
    let value = parse_pdb(&bytes).expect("valid PDB");
    assert_eq!(value["format"], "pdb");
    let container = &value["container"];
    assert_eq!(container["msf_version"], "7.00");
    assert_eq!(container["block_size"], MSF7_BLOCK_SIZE as u64);
    assert_eq!(container["free_block_map_block"], 2);
    assert_eq!(container["block_count_matches_file"], true);
    assert_eq!(container["stream_count"], 12);
    assert_eq!(container["streams"][1]["name"], "pdb_info");
    assert_eq!(container["streams"][2]["name"], "tpi");
    assert_eq!(container["streams"][3]["name"], "dbi");
    assert_eq!(container["streams"][4]["name"], "ipi");
    assert_eq!(container["streams"][5]["name"], "/names");
    assert_eq!(container["streams"][6]["name"], "/LinkInfo");
    assert_eq!(container["streams"][7]["name"], Value::Null);
    assert_eq!(container["streams"][0]["name"], "old_msf_directory");
    assert_eq!(value["truncated"], false);

    let info = &value["pdb_info"];
    assert_eq!(info["version"], 20140508);
    assert_eq!(info["version_label"], "VC140");
    assert_eq!(info["signature_timestamp"], 1_700_000_000u64);
    assert_eq!(info["age"], 1);
    assert_eq!(info["guid"], "01020304-0506-0708-090a-0b0c0d0e0f10");
    assert_eq!(info["features"], json!(["VC140"]));
    assert_eq!(info["contains_id_stream"], true);
    let named = info["named_stream_map"]["named_streams"]
        .as_array()
        .expect("named stream list");
    assert_eq!(named.len(), 2);
    assert_eq!(named[0]["name"], "/names");
    assert_eq!(named[0]["stream_index"], 5);
    assert_eq!(named[1]["name"], "/LinkInfo");
    assert_eq!(named[1]["stream_index"], 6);

    let dbi = &value["dbi"];
    assert_eq!(dbi["version_signature"], -1);
    assert_eq!(dbi["version"], 20091201);
    assert_eq!(dbi["version_label"], "V110");
    assert_eq!(dbi["age"], 1);
    assert_eq!(dbi["build_major"], 14);
    assert_eq!(dbi["build_minor"], 0);
    assert_eq!(dbi["new_version_format"], true);
    assert_eq!(dbi["machine_type"], 0x8664);
    assert_eq!(dbi["machine_label"], "amd64");
    assert_eq!(dbi["global_symbol_stream_index"], 8);
    assert_eq!(dbi["public_symbol_stream_index"], 9);
    assert_eq!(dbi["symbol_record_stream_index"], 10);
    assert_eq!(dbi["modules"]["count"], 1);
    assert_eq!(dbi["modules"]["items"][0]["module"], "main.obj");
    assert_eq!(
        dbi["modules"]["items"][0]["object_file"],
        "C:\\build\\main.obj"
    );
    assert_eq!(dbi["modules"]["items"][0]["stream_index"], 7);
    assert_eq!(dbi["modules"]["items"][0]["source_file_count"], 2);
    assert_eq!(dbi["file_info"]["source_file_count"], 2);
    assert_eq!(
        dbi["file_info"]["source_files"],
        json!(["C:\\src\\main.c", "shared.h"])
    );
    assert_eq!(dbi["section_contributions"]["version_label"], "ver60");
    assert_eq!(dbi["section_contributions"]["count"], 2);
    assert_eq!(dbi["section_contributions"]["total_bytes"], 24);
    assert_eq!(dbi["section_contributions"]["sections"][0]["section"], 1);
    assert_eq!(dbi["section_contributions"]["sections"][0]["count"], 2);
    assert_eq!(dbi["section_contributions"]["sections"][0]["bytes"], 24);
    assert_eq!(dbi["debug_header"][0]["type"], "fpo");
    assert_eq!(dbi["debug_header"][0]["stream_index"], 11);
    assert_eq!(dbi["debug_header"][1]["type"], "exception");
    assert_eq!(dbi["debug_header"][1]["stream_index"], Value::Null);

    let tpi = &value["tpi"];
    assert_eq!(tpi["version"], 20040203);
    assert_eq!(tpi["version_label"], "V80");
    assert_eq!(tpi["header_size"], 56);
    assert_eq!(tpi["type_index_begin"], 0x1000);
    assert_eq!(tpi["type_index_end"], 0x1002);
    assert_eq!(tpi["declared_type_count"], 2);
    assert_eq!(tpi["record_count"], 2);
    assert_eq!(tpi["record_count_matches_range"], true);
    assert_eq!(tpi["record_kinds"]["0x000a"], 1);
    assert_eq!(tpi["record_kinds"]["0x1505"], 1);
    assert_eq!(tpi["hash_stream_present"], false);
    assert_eq!(
        tpi["records_sha256"].as_str().map(str::len),
        Some(64),
        "TPI records digest"
    );

    let ipi = &value["ipi"];
    assert_eq!(ipi["stream_index"], 4);
    assert_eq!(ipi["record_count"], 1);
    assert_eq!(ipi["record_kinds"]["0x0001"], 1);

    let names = &value["names"];
    assert_eq!(names["signature"], 0xEFFE_EFFEu32);
    assert_eq!(names["hash_version"], 1);
    assert_eq!(names["string_count"], 2);
    assert_eq!(names["strings"], json!(["main-0.c", "shared.h"]));
    assert_eq!(names["name_count"], 2);
    assert_eq!(names["strings_truncated"], false);

    assert_eq!(value["link_info"]["stream_index"], 6);
    assert_eq!(value["link_info"]["size"], 0);
    assert_eq!(value["scope"]["codeview_type_records_decoded"], true);

    // Parsing is deterministic.
    let again = parse_pdb(&bytes).expect("valid PDB");
    assert_eq!(value, again);
}

#[test]
fn compares_semantic_pdb_differences_and_equality() {
    let old = parse_sample(0);
    let new = parse_sample(1);
    let diff = crate::diff::structured::compare_values("pdb", &old, &new, 10_000);
    assert_eq!(diff.format, "pdb");
    let paths: Vec<&str> = diff
        .changes
        .iter()
        .map(|change| change.path.as_str())
        .collect();
    for expected in [
        "$.pdb_info.age",
        "$.pdb_info.guid",
        "$.dbi.modules.items[0].module",
        "$.dbi.modules.items[0].object_file",
        "$.tpi.records_sha256",
        "$.container.streams[2].sha256",
        "$.names.strings[0]",
    ] {
        assert!(
            paths.contains(&expected),
            "missing semantic path {expected}: {paths:?}"
        );
    }
    let equal = super::super::structured::compare_values("pdb", &old, &old, 10_000);
    assert!(equal.changes.is_empty());

    let third = parse_sample(2);
    assert_eq!(third["tpi"]["record_count"], 3);
    assert_eq!(third["tpi"]["record_kinds"]["0x1504"], 1);
    assert_eq!(third["names"]["strings"][0], "main-2.c");
}

#[test]
fn parses_msf2_container_and_stream_directory() {
    let bytes = sample_msf2(0);
    let value = parse_pdb(&bytes).expect("valid MSF 2.00 fixture");
    assert_eq!(value["format"], "pdb");
    let container = &value["container"];
    assert_eq!(container["msf_version"], "2.00");
    assert_eq!(container["block_size"], 4096);
    assert_eq!(container["active_fpm"], 1);
    assert_eq!(container["stream_count"], 4);
    assert_eq!(container["streams"][0]["name"], "old_msf_directory");
    assert_eq!(container["streams"][1]["name"], Value::Null);
    assert_eq!(container["streams"][1]["size"], 12);
    assert_eq!(container["streams"][2]["size"], 10);
    assert_eq!(
        container["streams"][1]["sha256"].as_str().map(str::len),
        Some(64)
    );
    assert_eq!(value["pdb_info"], Value::Null);
    assert_eq!(value["dbi"], Value::Null);
    assert_eq!(value["tpi"], Value::Null);
    assert_eq!(value["names"], Value::Null);
    assert_eq!(value["scope"]["msf2_stream_contents_decoded"], false);
    assert_eq!(value["truncated"], false);

    let changed = parse_pdb(&sample_msf2(1)).expect("valid changed MSF 2.00 fixture");
    assert_ne!(
        value["container"]["streams"][1]["sha256"],
        changed["container"]["streams"][1]["sha256"]
    );
}

#[test]
fn rejects_malformed_and_truncated_msf7_inputs() {
    assert!(parse_pdb(&[]).is_err());
    assert!(parse_pdb(b"not a pdb file").is_err());

    let valid = sample_pdb(0);
    assert!(parse_pdb(&valid[..40]).is_err());
    assert!(parse_pdb(&valid[..valid.len() - 1]).is_err());
    assert!(parse_pdb(&valid[..valid.len() - MSF7_BLOCK_SIZE]).is_err());

    let mut bytes = valid.clone();
    bytes[..4].copy_from_slice(b"Bad!");
    assert!(parse_pdb(&bytes).is_err());

    let mut bytes = valid.clone();
    bytes[32..36].copy_from_slice(&123u32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    let mut bytes = valid.clone();
    bytes[36..40].copy_from_slice(&3u32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    let mut bytes = valid.clone();
    bytes[44..48].copy_from_slice(&3u32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    let mut bytes = valid.clone();
    bytes[52..56].copy_from_slice(&999u32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    let mut bytes = valid.clone();
    bytes[52..56].copy_from_slice(&0u32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    // Invalid directory block index in the block map.
    let mut bytes = valid.clone();
    let map_offset = 3 * MSF7_BLOCK_SIZE;
    bytes[map_offset..map_offset + 4].copy_from_slice(&0xFFFFu32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    // Invalid stream block index inside the directory.
    let mut bytes = valid.clone();
    let directory_block = u32::from_le_bytes(
        valid[map_offset..map_offset + 4]
            .try_into()
            .expect("directory block"),
    ) as usize;
    let directory_start = directory_block * MSF7_BLOCK_SIZE;
    // NumStreams(1) + 12 stream sizes = 13 u32 entries; stream 0's first block
    // index follows.
    let first_stream_block_entry = directory_start + 13 * 4;
    bytes[first_stream_block_entry..first_stream_block_entry + 4]
        .copy_from_slice(&0xFFFFu32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    // Invalid PDB info stream version.
    let mut bytes = valid.clone();
    let info_block = first_stream_block(&valid, MSF7_BLOCK_SIZE, 1);
    let info_offset = info_block * MSF7_BLOCK_SIZE;
    bytes[info_offset..info_offset + 4].copy_from_slice(&12345u32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    // DBI substream sizes no longer match the DBI stream length.
    let mut bytes = valid.clone();
    let dbi_block = first_stream_block(&valid, MSF7_BLOCK_SIZE, 3);
    let dbi_offset = dbi_block * MSF7_BLOCK_SIZE;
    let modi_size = u32::from_le_bytes(
        valid[dbi_offset + 24..dbi_offset + 28]
            .try_into()
            .expect("modi size"),
    );
    bytes[dbi_offset + 24..dbi_offset + 28].copy_from_slice(&(modi_size + 4).to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    // TPI record length runs past the record substream.
    let mut bytes = valid.clone();
    let tpi_block = first_stream_block(&valid, MSF7_BLOCK_SIZE, 2);
    let tpi_offset = tpi_block * MSF7_BLOCK_SIZE;
    bytes[tpi_offset + 56..tpi_offset + 58].copy_from_slice(&0xFFFFu16.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    // Unsupported TPI version.
    let mut bytes = valid.clone();
    bytes[tpi_offset..tpi_offset + 4].copy_from_slice(&123u32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    // /names stream with an invalid signature.
    let mut bytes = valid.clone();
    let names_block = first_stream_block(&valid, MSF7_BLOCK_SIZE, 5);
    let names_offset = names_block * MSF7_BLOCK_SIZE;
    bytes[names_offset..names_offset + 4].copy_from_slice(&0u32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());
}

#[test]
fn rejects_malformed_and_truncated_msf2_inputs() {
    let valid = sample_msf2(0);
    assert!(parse_pdb(&valid[..30]).is_err());
    assert!(parse_pdb(&valid[..valid.len() - 1]).is_err());

    let mut bytes = valid.clone();
    bytes[44..48].copy_from_slice(&123u32.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    let mut bytes = valid.clone();
    bytes[50..52].copy_from_slice(&u16::MAX.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    let mut bytes = valid.clone();
    bytes[48..50].copy_from_slice(&0u16.to_le_bytes());
    assert!(parse_pdb(&bytes).is_err());

    assert!(parse_pdb(MSF2_MAGIC).is_err());
}

fn push_u16le(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32le(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_cstr(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(text.as_bytes());
    out.push(0);
}

fn pdb_with_tpi_records(records: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut bytes = sample_pdb(0);
    let tpi = build_tpi_stream(records, 20040203, 0x1000);
    assert!(tpi.len() <= MSF7_BLOCK_SIZE);
    let block = first_stream_block(&bytes, MSF7_BLOCK_SIZE, 2);
    let start = block * MSF7_BLOCK_SIZE;
    bytes[start..start + tpi.len()].copy_from_slice(&tpi);
    for byte in &mut bytes[start + tpi.len()..start + MSF7_BLOCK_SIZE] {
        *byte = 0;
    }
    let map_block = u32::from_le_bytes(bytes[0x34..0x38].try_into().unwrap()) as usize;
    let dir_block = u32::from_le_bytes(
        bytes[map_block * MSF7_BLOCK_SIZE..map_block * MSF7_BLOCK_SIZE + 4]
            .try_into()
            .unwrap(),
    ) as usize;
    let size_offset = dir_block * MSF7_BLOCK_SIZE + 4 + 2 * 4;
    bytes[size_offset..size_offset + 4].copy_from_slice(&(tpi.len() as u32).to_le_bytes());
    bytes
}

fn fieldlist_member_record(kind: u16) -> Vec<u8> {
    let mut payload = Vec::new();
    match kind {
        0x150d => {
            push_u16le(&mut payload, 0x0003);
            push_u32le(&mut payload, 0x0074);
            push_u16le(&mut payload, 0);
            push_cstr(&mut payload, "x");
        }
        0x1502 => {
            push_u16le(&mut payload, 0x0003);
            push_u16le(&mut payload, 1);
            push_cstr(&mut payload, "RED");
            payload.extend_from_slice(&[0xf2, 0xf1]);
        }
        0x1511 => {
            push_u16le(&mut payload, 0x0013);
            push_u32le(&mut payload, 0x1007);
            push_u32le(&mut payload, 0);
            push_cstr(&mut payload, "foo");
        }
        0x150f => {
            push_u16le(&mut payload, 2);
            push_u32le(&mut payload, 0x1008);
            push_cstr(&mut payload, "bar");
        }
        0x150e => {
            push_u16le(&mut payload, 0x0003);
            push_u32le(&mut payload, 0x0074);
            push_cstr(&mut payload, "s");
            payload.extend_from_slice(&[0xf2, 0xf1]);
        }
        0x1400 => {
            push_u16le(&mut payload, 0x0003);
            push_u32le(&mut payload, 0x1009);
            push_u16le(&mut payload, 0x8002);
            push_u16le(&mut payload, 0);
        }
        0x1409 => {
            push_u16le(&mut payload, 0);
            push_u32le(&mut payload, 0x0074);
        }
        0x1510 => {
            push_u16le(&mut payload, 0);
            push_u32le(&mut payload, 0x1009);
            push_cstr(&mut payload, "N");
            payload.extend_from_slice(&[0xf2, 0xf1]);
        }
        0x1404 => {
            push_u32le(&mut payload, 0x100a);
            payload.extend_from_slice(&[0xf2, 0xf1]);
        }
        _ => {}
    }
    let mut out = Vec::new();
    push_u16le(&mut out, kind);
    out.extend_from_slice(&payload);
    out
}

fn sample_codeview_records() -> Vec<(u16, Vec<u8>)> {
    let mut modifier = Vec::new();
    push_u32le(&mut modifier, 0x0074);
    push_u16le(&mut modifier, 0x0005);
    modifier.extend_from_slice(&[0xf2, 0xf1]);

    let mut pointer = Vec::new();
    push_u32le(&mut pointer, 0x0074);
    push_u32le(&mut pointer, 0x0001_040c);

    let mut procedure = Vec::new();
    push_u32le(&mut procedure, 0x0003);
    push_u16le(&mut procedure, 0x0200);
    push_u16le(&mut procedure, 2);
    push_u32le(&mut procedure, 0x1004);

    let mut arglist = Vec::new();
    push_u32le(&mut arglist, 2);
    push_u32le(&mut arglist, 0x0074);
    push_u32le(&mut arglist, 0x0003);

    let mut bitfield = Vec::new();
    push_u32le(&mut bitfield, 0x0074);
    bitfield.push(5);
    bitfield.push(3);

    let mut array = Vec::new();
    push_u32le(&mut array, 0x0074);
    push_u32le(&mut array, 0x0074);
    push_u16le(&mut array, 16);
    array.push(0);

    let mut structure = Vec::new();
    push_u16le(&mut structure, 2);
    push_u16le(&mut structure, 0x0003);
    push_u32le(&mut structure, 0x1006);
    push_u32le(&mut structure, 0);
    push_u32le(&mut structure, 0);
    push_u16le(&mut structure, 24);
    push_cstr(&mut structure, "Point");

    let mut class = Vec::new();
    push_u16le(&mut class, 1);
    push_u16le(&mut class, 0x0300);
    push_u32le(&mut class, 0x1006);
    push_u32le(&mut class, 0);
    push_u32le(&mut class, 0);
    push_u16le(&mut class, 0x8002);
    push_u16le(&mut class, 16);
    push_cstr(&mut class, "Base");
    push_cstr(&mut class, ".?AVBase@@");

    let mut union = Vec::new();
    push_u16le(&mut union, 1);
    push_u16le(&mut union, 0);
    push_u32le(&mut union, 0x1006);
    push_u16le(&mut union, 8);
    push_cstr(&mut union, "Value");

    let mut enumeration = Vec::new();
    push_u16le(&mut enumeration, 2);
    push_u16le(&mut enumeration, 0);
    push_u32le(&mut enumeration, 0x0074);
    push_u32le(&mut enumeration, 0x1006);
    push_cstr(&mut enumeration, "Mode");

    let mut fieldlist = Vec::new();
    for kind in [
        0x150d, 0x1502, 0x1511, 0x150f, 0x150e, 0x1400, 0x1409, 0x1510, 0x1404,
    ] {
        fieldlist.extend_from_slice(&fieldlist_member_record(kind));
    }

    let mut methodlist = Vec::new();
    push_u16le(&mut methodlist, 0x0013);
    push_u16le(&mut methodlist, 0);
    push_u32le(&mut methodlist, 0x1007);
    push_u32le(&mut methodlist, 0);
    push_u16le(&mut methodlist, 0x0003);
    push_u16le(&mut methodlist, 0);
    push_u32le(&mut methodlist, 0x1008);

    vec![
        (0x1001, modifier),
        (0x1002, pointer),
        (0x1008, procedure),
        (0x1201, arglist),
        (0x1205, bitfield),
        (0x1503, array),
        (0x1505, structure),
        (0x1504, class),
        (0x1506, union),
        (0x1507, enumeration),
        (0x1203, fieldlist),
        (0x1206, methodlist),
        (0x1601, {
            let mut payload = Vec::new();
            push_u32le(&mut payload, 0x1000);
            push_u32le(&mut payload, 0x1008);
            push_cstr(&mut payload, "func");
            payload
        }),
        (0x1605, {
            let mut payload = Vec::new();
            push_u32le(&mut payload, 0);
            push_cstr(&mut payload, "source.c");
            payload
        }),
    ]
}

#[test]
fn decodes_common_codeview_type_records_into_summaries() {
    let bytes = pdb_with_tpi_records(&sample_codeview_records());
    let value = parse_pdb(&bytes).expect("valid PDB with type records");
    let tpi = &value["tpi"];
    assert_eq!(tpi["record_count"], 14);
    assert_eq!(tpi["decoded_record_count"], 14);
    assert_eq!(tpi["malformed_record_count"], 0);
    assert_eq!(tpi["record_summaries_truncated"], false);
    assert_eq!(
        tpi["record_summaries_sha256"].as_str().map(str::len),
        Some(64)
    );
    let summaries = tpi["record_summaries"].as_array().unwrap();
    assert_eq!(summaries.len(), 14);

    let find = |kind_name: &str| {
        summaries
            .iter()
            .find(|summary| summary["kind_name"] == kind_name)
            .unwrap_or_else(|| panic!("missing summary {kind_name}"))
    };

    let modifier = find("LF_MODIFIER");
    assert_eq!(modifier["summary"]["modified_type"], 0x74);
    assert_eq!(modifier["summary"]["modified_type_name"], "int32");
    assert_eq!(modifier["summary"]["constant"], true);
    assert_eq!(modifier["summary"]["unaligned"], true);
    assert_eq!(modifier["summary"]["volatile"], false);

    let pointer = find("LF_POINTER");
    assert_eq!(pointer["summary"]["referent_type"], 0x74);
    assert_eq!(pointer["summary"]["pointer_kind"], "near64");
    assert_eq!(pointer["summary"]["pointer_mode"], "pointer");
    assert_eq!(pointer["summary"]["constant"], true);
    assert_eq!(pointer["summary"]["size_bytes"], 8);

    let procedure = find("LF_PROCEDURE");
    assert_eq!(procedure["summary"]["return_type_name"], "void");
    assert_eq!(procedure["summary"]["calling_convention_name"], "near_c");
    assert_eq!(procedure["summary"]["is_constructor"], true);
    assert_eq!(procedure["summary"]["parameter_count"], 2);
    assert_eq!(procedure["summary"]["argument_list"], 0x1004);

    let arglist = find("LF_ARGLIST");
    assert_eq!(arglist["summary"]["count"], 2);
    assert_eq!(arglist["summary"]["arguments"], json!([0x74, 3]));
    assert_eq!(arglist["summary"]["truncated"], false);

    let bitfield = find("LF_BITFIELD");
    assert_eq!(bitfield["summary"]["underlying_type_name"], "int32");
    assert_eq!(bitfield["summary"]["bit_length"], 5);
    assert_eq!(bitfield["summary"]["bit_position"], 3);

    let array = find("LF_ARRAY");
    assert_eq!(array["summary"]["element_type_name"], "int32");
    assert_eq!(array["summary"]["dimensions"], json!([16]));

    let structure = find("LF_STRUCTURE");
    assert_eq!(structure["summary"]["record_kind"], "structure");
    assert_eq!(structure["summary"]["name"], "Point");
    assert_eq!(structure["summary"]["size"], 24);
    assert_eq!(structure["summary"]["member_count"], 2);
    assert_eq!(structure["summary"]["properties"]["packed"], true);

    let class = find("LF_CLASS");
    assert_eq!(class["summary"]["name"], "Base");
    assert_eq!(class["summary"]["unique_name"], ".?AVBase@@");
    assert_eq!(class["summary"]["size"], 16);
    assert_eq!(class["summary"]["properties"]["has_unique_name"], true);

    let union = find("LF_UNION");
    assert_eq!(union["summary"]["record_kind"], "union");
    assert_eq!(union["summary"]["name"], "Value");
    assert_eq!(union["summary"]["size"], 8);

    let enumeration = find("LF_ENUM");
    assert_eq!(enumeration["summary"]["record_kind"], "enumeration");
    assert_eq!(enumeration["summary"]["underlying_type_name"], "int32");
    assert_eq!(enumeration["summary"]["name"], "Mode");

    let fieldlist = find("LF_FIELDLIST");
    let members = fieldlist["summary"]["members"].as_array().unwrap();
    assert_eq!(members.len(), 8);
    assert_eq!(fieldlist["summary"]["members_truncated"], false);
    assert_eq!(fieldlist["summary"]["continuation"], 0x100a);
    assert_eq!(members[0]["kind"], "member");
    assert_eq!(members[0]["name"], "x");
    assert_eq!(members[0]["offset"], 0);
    assert_eq!(members[0]["type_name"], "int32");
    assert_eq!(members[1]["kind"], "enumerate");
    assert_eq!(members[1]["name"], "RED");
    assert_eq!(members[1]["value"], 1);
    assert_eq!(members[2]["kind"], "one_method");
    assert_eq!(members[2]["name"], "foo");
    assert_eq!(members[2]["method_properties"], "introducing_virtual");
    assert_eq!(members[2]["vtable_offset"], 0);
    assert_eq!(members[3]["kind"], "method");
    assert_eq!(members[3]["overload_count"], 2);
    assert_eq!(members[4]["kind"], "static_member");
    assert_eq!(members[5]["kind"], "base_class");
    assert_eq!(members[6]["kind"], "vfunctab");
    assert_eq!(members[7]["kind"], "nested_type");

    let methodlist = find("LF_METHODLIST");
    assert_eq!(methodlist["summary"]["method_count"], 2);
    assert_eq!(
        methodlist["summary"]["methods"][0]["method_properties"],
        "introducing_virtual"
    );
    assert_eq!(methodlist["summary"]["methods"][0]["vtable_offset"], 0);

    let func_id = find("LF_FUNC_ID");
    assert_eq!(func_id["summary"]["name"], "func");
    assert_eq!(func_id["summary"]["function_type"], 0x1008);
    let string_id = find("LF_STRING_ID");
    assert_eq!(string_id["summary"]["text"], "source.c");
    assert_eq!(modifier["record_sha256"].as_str().map(str::len), Some(64));
    let again = parse_pdb(&bytes).unwrap();
    assert_eq!(value, again);
}

#[test]
fn handles_malformed_and_truncated_codeview_records_and_caps() {
    let mut malformed_procedure = Vec::new();
    push_u16le(&mut malformed_procedure, 1);
    push_u16le(&mut malformed_procedure, 2);
    let mut oversized_arglist = Vec::new();
    let count = (MAX_TPI_ARGLIST_ENTRIES + 4) as u32;
    push_u32le(&mut oversized_arglist, count);
    for index in 0..count {
        push_u32le(&mut oversized_arglist, index & 0x7f);
    }
    let bytes = pdb_with_tpi_records(&[(0x1008, malformed_procedure), (0x1201, oversized_arglist)]);
    let value = parse_pdb(&bytes).expect("malformed record should be isolated");
    let tpi = &value["tpi"];
    assert_eq!(tpi["record_count"], 2);
    assert_eq!(tpi["decoded_record_count"], 1);
    assert_eq!(tpi["malformed_record_count"], 1);
    let summaries = tpi["record_summaries"].as_array().unwrap();
    assert_eq!(summaries[0]["malformed"], true);
    assert_eq!(summaries[1]["kind_name"], "LF_ARGLIST");
    assert_eq!(summaries[1]["summary"]["count"], count);
    assert_eq!(summaries[1]["summary"]["truncated"], true);
    assert_eq!(
        summaries[1]["summary"]["arguments"]
            .as_array()
            .unwrap()
            .len(),
        MAX_TPI_ARGLIST_ENTRIES
    );

    // Direct decoder checks for primitive type names, malformed numeric/array
    // forms and ID records.
    assert_eq!(cv_primitive_type_name(0x0074).as_deref(), Some("int32"));
    assert_eq!(
        cv_primitive_type_name(0x0674).as_deref(),
        Some("near64_ptr(int32)")
    );
    assert!(decode_codeview_record(0x1503, &[0u8; 3]).is_err());
    assert!(decode_codeview_record(0x1505, &[0u8; 4]).is_err());
    assert!(decode_codeview_record(0x1205, &[0u8; 2]).is_err());
    let mut array_no_terminator = Vec::new();
    push_u32le(&mut array_no_terminator, 0x74);
    push_u32le(&mut array_no_terminator, 0x74);
    push_u16le(&mut array_no_terminator, 4);
    assert!(decode_codeview_record(0x1503, &array_no_terminator).is_err());

    let mut buildinfo = Vec::new();
    push_u16le(&mut buildinfo, 2);
    push_u32le(&mut buildinfo, 1);
    push_u32le(&mut buildinfo, 2);
    let decoded = decode_codeview_record(0x1603, &buildinfo).unwrap();
    assert_eq!(decoded["count"], 2);
    assert_eq!(decoded["items"], json!([1, 2]));
    let mut udt_line = Vec::new();
    push_u32le(&mut udt_line, 0x1001);
    push_u32le(&mut udt_line, 2);
    push_u32le(&mut udt_line, 99);
    let decoded = decode_codeview_record(0x1606, &udt_line).unwrap();
    assert_eq!(decoded["line"], 99);
}

#[test]
fn summarizes_msf2_stream_payloads_with_bounded_samples() {
    let value = parse_pdb(&sample_msf2(0)).expect("valid MSF 2.00 fixture");
    assert_eq!(value["scope"]["msf2_stream_contents_decoded"], false);
    assert_eq!(value["scope"]["msf2_stream_summaries_decoded"], true);
    let stream = &value["container"]["streams"][1];
    assert_eq!(stream["size"], 12);
    assert_eq!(stream["payload_summary"]["sampled_prefix_bytes"], 12);
    assert_eq!(stream["payload_summary"]["sampled_suffix_bytes"], 12);
    assert_eq!(
        stream["payload_summary"]["prefix_hex"],
        "7064622d73747265616d2d30"
    );
    assert_eq!(
        stream["payload_summary"]["suffix_hex"],
        "7064622d73747265616d2d30"
    );
    assert_eq!(stream["payload_summary"]["prefix_nonzero_bytes"], 12);
}

#[test]
fn magic_constants_have_expected_lengths() {
    assert_eq!(MSF7_MAGIC.len(), 32);
    assert_eq!(MSF2_MAGIC.len(), 44);
    assert!(looks_like_pdb(MSF7_MAGIC));
    assert!(looks_like_pdb(MSF2_MAGIC));
    assert!(!looks_like_pdb(b"not a pdb"));
}

#[test]
fn pdb_survives_generic_malformed_corpus() {
    let msf7 = sample_pdb(0);
    malicious::audit_parser("pdb-msf7", &msf7, &[], parse_pdb);
    let msf2 = sample_msf2(0);
    malicious::audit_parser("pdb-msf2", &msf2, &[], parse_pdb);
}
