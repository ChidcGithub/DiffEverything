//! Unit tests for the Microsoft PDB/MSF parser, compiled as a child of
//! `diff::pdb`.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;

#[path = "../../support/pdb_builder.rs"]
mod builder;

use builder::{
    MSF2_MAGIC, MSF7_BLOCK_SIZE, MSF7_MAGIC, first_stream_block, sample_msf2, sample_pdb,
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
    assert_eq!(value["scope"]["codeview_type_records_decoded"], false);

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
