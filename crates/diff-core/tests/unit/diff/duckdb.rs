//! Unit tests for the DuckDB header/storage metadata parser.
use super::*;

fn write_u64(buf: &mut [u8], pos: usize, value: u64) {
    buf[pos..pos + 8].copy_from_slice(&value.to_le_bytes());
}

fn database_header_slot(header: &[u64; 7]) -> Vec<u8> {
    let mut slot = vec![0u8; MAIN_HEADER_SIZE];
    for (index, value) in header.iter().enumerate() {
        write_u64(&mut slot, BLOCK_HEADER_SIZE + index * 8, *value);
    }
    slot
}

#[allow(clippy::too_many_arguments)]
fn build_duckdb(
    version: u64,
    flags0: u64,
    git_desc: &str,
    git_hash: &str,
    h1: [u64; 7],
    h2: [u64; 7],
    block_count_in_file: u64,
    block_alloc_size: u64,
) -> Vec<u8> {
    let mut bytes = vec![0u8; MAIN_HEADER_SIZE];
    bytes[8..12].copy_from_slice(b"DUCK");
    write_u64(&mut bytes, 12, version);
    write_u64(&mut bytes, 20, flags0);
    write_u64(&mut bytes, 28, 0);
    write_u64(&mut bytes, 36, 0);
    write_u64(&mut bytes, 44, 0);
    let desc = git_desc.as_bytes();
    bytes[52..52 + desc.len().min(32)].copy_from_slice(&desc[..desc.len().min(32)]);
    let hash = git_hash.as_bytes();
    bytes[84..84 + hash.len().min(32)].copy_from_slice(&hash[..hash.len().min(32)]);
    bytes[124] = 0xAB;
    bytes[140] = 0xCD;
    let h1_slot = database_header_slot(&h1);
    let h2_slot = database_header_slot(&h2);
    bytes.extend_from_slice(&h1_slot);
    bytes.extend_from_slice(&h2_slot);
    bytes.resize(
        BLOCK_REGION_OFFSET + (block_count_in_file * block_alloc_size) as usize,
        0,
    );
    bytes
}

fn valid_headers() -> ([u64; 7], [u64; 7]) {
    (
        [2, 7, u64::MAX, 2, 16_384, 2048, 69],
        [1, 5, 0, 1, 16_384, 2048, 69],
    )
}

#[test]
fn parses_main_header_and_active_database_header() {
    let (h1, h2) = valid_headers();
    let bytes = build_duckdb(64, 0, "v1.1.0", "deadbeef", h1, h2, 2, 16_384);
    let value = parse_duckdb(&bytes).expect("valid duckdb header");
    assert_eq!(value["format"], "duckdb");
    assert_eq!(value["header"]["magic"], "DUCK");
    assert_eq!(value["header"]["magic_offset"], 8);
    assert_eq!(value["header"]["version_number"], 64);
    assert_eq!(value["header"]["version_label"], "v0.9.x-v1.1.x");
    assert_eq!(value["header"]["encrypted"], false);
    assert_eq!(value["header"]["library_git_desc"], "v1.1.0");
    assert_eq!(value["header"]["library_git_hash"], "deadbeef");
    assert_eq!(
        value["header"]["database_identifier"],
        "ab000000000000000000000000000000"
    );
    assert_eq!(value["database_headers"][0]["slot"], "h1");
    assert_eq!(value["database_headers"][0]["valid"], true);
    assert_eq!(value["database_headers"][0]["iteration"], 2);
    assert_eq!(value["database_headers"][0]["free_list"], Value::Null);
    assert_eq!(value["database_headers"][1]["slot"], "h2");
    assert_eq!(value["active_header"], "h1");
    assert_eq!(value["storage"]["iteration"], 2);
    assert_eq!(value["storage"]["meta_block"], 7);
    assert_eq!(value["storage"]["block_count"], 2);
    assert_eq!(value["storage"]["block_alloc_size"], 16_384);
    assert_eq!(value["storage"]["vector_size"], 2048);
    assert_eq!(value["storage"]["storage_compatibility"], 69);
    assert_eq!(value["storage"]["storage_compatibility_label"], "v2.0.x");
    assert_eq!(value["storage"]["file_blocks"], 2);
    assert_eq!(value["storage"]["block_count_matches_file"], true);
    assert_eq!(value["scope"]["catalog_parsed"], false);
}

#[test]
fn selects_higher_iteration_and_reports_encryption() {
    let (_, mut h2) = valid_headers();
    h2[0] = 5;
    h2[1] = 11;
    h2[3] = 1;
    let bytes = build_duckdb(
        999,
        1,
        "v2.0.0",
        "cafebabe",
        [1, 1, 0, 1, 16_384, 2048, 69],
        h2,
        1,
        16_384,
    );
    let value = parse_duckdb(&bytes).expect("valid duckdb header");
    assert_eq!(value["header"]["encrypted"], true);
    assert_eq!(value["header"]["version_label"], "deprecated-sentinel");
    assert_eq!(value["active_header"], "h2");
    assert_eq!(value["storage"]["iteration"], 5);
    assert_eq!(value["storage"]["meta_block"], 11);
    assert_eq!(value["storage"]["free_list"], Value::Null);
    assert_eq!(value["storage"]["encrypted"], true);
}

#[test]
fn rejects_malformed_duckdb_headers() {
    assert!(parse_duckdb(b"short").is_err());
    assert!(parse_duckdb(b"not a duckdb file").is_err());
    let (h1, h2) = valid_headers();
    let mut no_magic = build_duckdb(64, 0, "x", "y", h1, h2, 1, 16_384);
    no_magic[8..12].copy_from_slice(b"NOPE");
    assert!(parse_duckdb(&no_magic).is_err());

    let truncated = build_duckdb(64, 0, "x", "y", h1, h2, 1, 16_384);
    assert!(parse_duckdb(&truncated[..7000]).is_err());

    let mut bad_version = build_duckdb(64, 0, "x", "y", h1, h2, 1, 16_384);
    write_u64(&mut bad_version, 12, 0);
    assert!(parse_duckdb(&bad_version).is_err());

    let bad_h1 = [1, 1, 0, 1, 999, 2048, 69];
    let bad_h2 = [1, 1, 0, 1, 16_384, 123, 69];
    let bad_slots = build_duckdb(64, 0, "x", "y", bad_h1, bad_h2, 1, 16_384);
    assert!(parse_duckdb(&bad_slots).is_err());
}
