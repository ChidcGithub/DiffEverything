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

// ---------------------------------------------------------------------------
// Catalog/free-list/checkpoint fixture helpers
// ---------------------------------------------------------------------------

const TEST_BLOCK_ALLOC: usize = 16_384;
const TEST_TABLE_SLOT: u8 = 63;
const TEST_FREE_LIST_SLOT: u8 = 62;

fn test_checksum(bytes: &[u8]) -> u64 {
    assert_eq!(bytes.len() % 8, 0);
    let mut result = 5381u64;
    for chunk in bytes.as_chunks::<8>().0 {
        let word = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        result ^= word.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    }
    result
}

fn test_metadata_block_size(alloc: usize) -> usize {
    (((alloc - 8) / 64) / 8) * 8
}

fn write_u16(buf: &mut Vec<u8>, value: u16) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn write_field(buf: &mut Vec<u8>, field: u16) {
    write_u16(buf, field);
}

fn write_varint_u64(buf: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        buf.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn write_varint_i64(buf: &mut Vec<u8>, mut value: i64) {
    loop {
        let byte = (value as u8) & 0x7F;
        value >>= 7;
        let done = (value == 0 && (byte & 0x40) == 0) || (value == -1 && (byte & 0x40) != 0);
        if done {
            buf.push(byte);
            break;
        }
        buf.push(byte | 0x80);
    }
}

fn write_string(buf: &mut Vec<u8>, value: &str) {
    write_varint_u64(buf, value.len() as u64);
    buf.extend_from_slice(value.as_bytes());
}

fn metadata_block_with_links(alloc: usize, slots: &[(usize, Vec<u8>, u64)]) -> Vec<u8> {
    let meta_size = test_metadata_block_size(alloc);
    let mut block = vec![0u8; alloc];
    for index in 0..64usize {
        let base = 8 + index * meta_size;
        block[base..base + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    }
    for (index, payload, next_raw) in slots {
        assert!(*index < 64);
        let base = 8 + *index * meta_size;
        block[base..base + 8].copy_from_slice(&next_raw.to_le_bytes());
        let copy_len = payload.len().min(meta_size - 8);
        block[base + 8..base + 8 + copy_len].copy_from_slice(&payload[..copy_len]);
    }
    let checksum = test_checksum(&block[8..]);
    block[0..8].copy_from_slice(&checksum.to_le_bytes());
    block
}

fn build_catalog_payload(entries: Vec<Vec<u8>>) -> Vec<u8> {
    let mut buf = Vec::new();
    write_field(&mut buf, 100);
    write_varint_u64(&mut buf, entries.len() as u64);
    for entry in entries {
        buf.extend_from_slice(&entry);
    }
    write_u16(&mut buf, MESSAGE_TERMINATOR);
    buf
}

fn build_schema_entry(name: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    write_field(&mut buf, 99);
    write_varint_u64(&mut buf, 2);
    write_field(&mut buf, 100);
    buf.push(1);
    write_field(&mut buf, 100);
    write_varint_u64(&mut buf, 2);
    if !name.is_empty() {
        write_field(&mut buf, 102);
        write_string(&mut buf, name);
    }
    write_field(&mut buf, 105);
    write_varint_u64(&mut buf, 0);
    write_u16(&mut buf, MESSAGE_TERMINATOR);
    write_u16(&mut buf, MESSAGE_TERMINATOR);
    buf
}

fn write_column(buf: &mut Vec<u8>, name: &str, logical_type: u64, compression: u64) {
    if !name.is_empty() {
        write_field(buf, 100);
        write_string(buf, name);
    }
    write_field(buf, 101);
    write_field(buf, 100);
    write_varint_u64(buf, logical_type);
    write_u16(buf, MESSAGE_TERMINATOR);
    write_field(buf, 103);
    write_varint_u64(buf, 0);
    write_field(buf, 104);
    write_varint_u64(buf, compression);
    write_u16(buf, MESSAGE_TERMINATOR);
}

fn build_table_prefix_open(schema: &str, table: &str, declared_columns: u64) -> Vec<u8> {
    let mut buf = Vec::new();
    write_field(&mut buf, 99);
    write_varint_u64(&mut buf, 1);
    write_field(&mut buf, 100);
    buf.push(1);
    write_field(&mut buf, 100);
    write_varint_u64(&mut buf, 1);
    if !schema.is_empty() {
        write_field(&mut buf, 102);
        write_string(&mut buf, schema);
    }
    write_field(&mut buf, 105);
    write_varint_u64(&mut buf, 0);
    if !table.is_empty() {
        write_field(&mut buf, 200);
        write_string(&mut buf, table);
    }
    write_field(&mut buf, 201);
    write_field(&mut buf, 100);
    write_varint_u64(&mut buf, declared_columns);
    buf
}

fn build_table_prefix(schema: &str, table: &str, columns: &[(&str, u64, u64)]) -> Vec<u8> {
    let mut buf = build_table_prefix_open(schema, table, columns.len() as u64);
    for (name, logical_type, compression) in columns {
        write_column(&mut buf, name, *logical_type, *compression);
    }
    write_u16(&mut buf, MESSAGE_TERMINATOR);
    write_u16(&mut buf, MESSAGE_TERMINATOR);
    buf
}

fn finish_table_entry_with_index_pointers(
    mut buf: Vec<u8>,
    table_pointer: u64,
    total_rows: u64,
    index_pointers: &[(i64, u32)],
) -> Vec<u8> {
    write_field(&mut buf, 101);
    write_field(&mut buf, 100);
    write_varint_u64(&mut buf, table_pointer);
    write_u16(&mut buf, MESSAGE_TERMINATOR);
    write_field(&mut buf, 102);
    write_varint_u64(&mut buf, total_rows);
    write_field(&mut buf, 103);
    write_varint_u64(&mut buf, index_pointers.len() as u64);
    for (block_id, offset) in index_pointers {
        write_field(&mut buf, 100);
        write_varint_i64(&mut buf, *block_id);
        if *offset != 0 {
            write_field(&mut buf, 101);
            write_varint_u64(&mut buf, u64::from(*offset));
        }
        write_u16(&mut buf, MESSAGE_TERMINATOR);
    }
    write_u16(&mut buf, MESSAGE_TERMINATOR);
    buf
}

fn finish_table_entry(buf: Vec<u8>, table_pointer: u64, total_rows: u64) -> Vec<u8> {
    finish_table_entry_with_index_pointers(buf, table_pointer, total_rows, &[])
}

fn build_table_entry(
    schema: &str,
    table: &str,
    columns: &[(&str, u64, u64)],
    table_pointer: u64,
    total_rows: u64,
) -> Vec<u8> {
    finish_table_entry(
        build_table_prefix(schema, table, columns),
        table_pointer,
        total_rows,
    )
}

fn build_table_entry_with_index_pointers(
    schema: &str,
    table: &str,
    columns: &[(&str, u64, u64)],
    table_pointer: u64,
    total_rows: u64,
    index_pointers: &[(i64, u32)],
) -> Vec<u8> {
    finish_table_entry_with_index_pointers(
        build_table_prefix(schema, table, columns),
        table_pointer,
        total_rows,
        index_pointers,
    )
}

fn build_free_list_payload(
    entries: &[i64],
    multi_use: &[(i64, u32)],
    metadata_blocks: &[(i64, u64)],
) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    for block_id in entries {
        buf.extend_from_slice(&block_id.to_le_bytes());
    }
    buf.extend_from_slice(&(multi_use.len() as u64).to_le_bytes());
    for (block_id, usage_count) in multi_use {
        buf.extend_from_slice(&block_id.to_le_bytes());
        buf.extend_from_slice(&usage_count.to_le_bytes());
    }
    buf.extend_from_slice(&(metadata_blocks.len() as u64).to_le_bytes());
    for (block_id, free_mask) in metadata_blocks {
        buf.extend_from_slice(&block_id.to_le_bytes());
        buf.extend_from_slice(&free_mask.to_le_bytes());
    }
    buf
}

fn build_catalog_file(
    version: u64,
    catalog: Option<&[u8]>,
    free_list: Option<&[u8]>,
    table_slot: Option<&[u8]>,
    block_count: u64,
) -> Vec<u8> {
    let meta_block = if catalog.is_some() { 0 } else { u64::MAX };
    let free_list_pointer = if free_list.is_some() {
        u64::from(TEST_FREE_LIST_SLOT) << 56
    } else {
        u64::MAX
    };
    let h1 = [
        2,
        meta_block,
        free_list_pointer,
        block_count,
        TEST_BLOCK_ALLOC as u64,
        2048,
        69,
    ];
    let h2 = [
        1,
        u64::MAX,
        0,
        block_count,
        TEST_BLOCK_ALLOC as u64,
        2048,
        69,
    ];
    let meta_size = test_metadata_block_size(TEST_BLOCK_ALLOC);
    let data_capacity = meta_size - 8;
    let mut slots: Vec<(usize, Vec<u8>, u64)> = Vec::new();
    if let Some(catalog_bytes) = catalog {
        if catalog_bytes.is_empty() {
            slots.push((0, Vec::new(), u64::MAX));
        } else {
            let chunks = catalog_bytes.chunks(data_capacity).collect::<Vec<_>>();
            for (index, chunk) in chunks.iter().enumerate() {
                let next_raw = if index + 1 < chunks.len() {
                    ((index + 1) as u64) << 56
                } else {
                    u64::MAX
                };
                slots.push((index, (*chunk).to_vec(), next_raw));
            }
        }
    }
    if let Some(free_list_bytes) = free_list {
        slots.push((
            TEST_FREE_LIST_SLOT as usize,
            free_list_bytes.to_vec(),
            u64::MAX,
        ));
    }
    if let Some(table_bytes) = table_slot {
        slots.push((TEST_TABLE_SLOT as usize, table_bytes.to_vec(), u64::MAX));
    }
    let block = metadata_block_with_links(TEST_BLOCK_ALLOC, &slots);
    let mut bytes = build_duckdb(
        version,
        0,
        "v1.1.0",
        "deadbeef",
        h1,
        h2,
        block_count,
        TEST_BLOCK_ALLOC as u64,
    );
    let start = BLOCK_REGION_OFFSET;
    bytes[start..start + block.len()].copy_from_slice(&block);
    bytes
}

fn install_header_checksums(bytes: &mut [u8]) {
    let main_checksum = test_checksum(&bytes[8..MAIN_HEADER_SIZE]);
    bytes[0..8].copy_from_slice(&main_checksum.to_le_bytes());
    for offset in [FIRST_DATABASE_HEADER, SECOND_DATABASE_HEADER] {
        let checksum = test_checksum(&bytes[offset + 8..offset + MAIN_HEADER_SIZE]);
        bytes[offset..offset + 8].copy_from_slice(&checksum.to_le_bytes());
    }
}

fn build_catalog_file_with_block0(version: u64, block: Vec<u8>) -> Vec<u8> {
    let h1 = [2, 0, u64::MAX, 1, TEST_BLOCK_ALLOC as u64, 2048, 69];
    let h2 = [1, u64::MAX, 0, 1, TEST_BLOCK_ALLOC as u64, 2048, 69];
    let mut bytes = build_duckdb(
        version,
        0,
        "v1.1.0",
        "deadbeef",
        h1,
        h2,
        1,
        TEST_BLOCK_ALLOC as u64,
    );
    let start = BLOCK_REGION_OFFSET;
    bytes[start..start + block.len()].copy_from_slice(&block);
    bytes
}

#[test]
fn parses_catalog_entries_free_list_and_checkpoint() {
    let table_pointer = u64::from(TEST_TABLE_SLOT) << 56;
    let catalog = build_catalog_payload(vec![
        build_schema_entry("main"),
        build_table_entry_with_index_pointers(
            "main",
            "users",
            &[("id", 13, 0), ("name", 25, 7)],
            table_pointer,
            3,
            &[(0, 42)],
        ),
        build_schema_entry("sales"),
        build_table_entry("sales", "orders", &[("order_id", 14, 0)], table_pointer, 12),
    ]);
    let free_list = build_free_list_payload(&[5, 2], &[(7, 3)], &[(0, 0b11)]);
    let mut bytes = build_catalog_file(
        64,
        Some(&catalog),
        Some(&free_list),
        Some(b"row-group-checkpoint"),
        8,
    );
    install_header_checksums(&mut bytes);
    let value = parse_duckdb(&bytes).expect("valid duckdb catalog");
    assert_eq!(value["format"], "duckdb");
    assert_eq!(value["header"]["checksum_valid"], true);
    assert_eq!(value["database_headers"][0]["checksum_valid"], true);
    assert_eq!(value["catalog"]["status"], "parsed");
    assert_eq!(value["catalog"]["parsed"], true);
    assert_eq!(value["catalog"]["supported_version"], true);
    assert_eq!(value["catalog"]["declared_entry_count"], 4);
    assert_eq!(value["catalog"]["entries_decoded"], 4);
    assert_eq!(value["catalog"]["truncated"], false);
    assert_eq!(value["catalog"]["schemas"][0]["name"], "main");
    assert_eq!(value["catalog"]["schemas"][1]["name"], "sales");
    assert_eq!(value["catalog"]["tables"][0]["schema"], "main");
    assert_eq!(value["catalog"]["tables"][0]["name"], "users");
    assert_eq!(value["catalog"]["tables"][0]["columns"][0]["name"], "id");
    assert_eq!(
        value["catalog"]["tables"][0]["columns"][0]["logical_type"],
        "INTEGER"
    );
    assert_eq!(
        value["catalog"]["tables"][0]["columns"][1]["logical_type"],
        "VARCHAR"
    );
    assert_eq!(
        value["catalog"]["tables"][0]["columns"][1]["compression_type"],
        "FSST"
    );
    assert_eq!(value["catalog"]["tables"][0]["checkpoint"]["total_rows"], 3);
    assert_eq!(
        value["catalog"]["tables"][0]["checkpoint"]["table_pointer"]["block_id"],
        0
    );
    assert_eq!(
        value["catalog"]["tables"][0]["checkpoint"]["table_pointer"]["block_index"],
        TEST_TABLE_SLOT
    );
    assert_eq!(
        value["catalog"]["tables"][0]["checkpoint"]["index_pointer_count"],
        1
    );
    assert_eq!(
        value["catalog"]["tables"][0]["checkpoint"]["index_pointers"][0]["block_id"],
        0
    );
    assert_eq!(
        value["catalog"]["tables"][0]["checkpoint"]["index_pointers"][0]["offset"],
        42
    );
    assert_eq!(value["catalog"]["tables"][1]["schema"], "sales");
    assert_eq!(value["catalog"]["tables"][1]["name"], "orders");
    assert_eq!(
        value["catalog"]["tables"][1]["checkpoint"]["total_rows"],
        12
    );
    assert_eq!(value["free_list"]["status"], "parsed");
    assert_eq!(value["free_list"]["entries"], serde_json::json!([2, 5]));
    assert_eq!(value["free_list"]["entry_count"], 2);
    assert_eq!(value["free_list"]["multi_use_blocks"][0]["block_id"], 7);
    assert_eq!(value["free_list"]["multi_use_blocks"][0]["usage_count"], 3);
    assert_eq!(value["free_list"]["metadata_blocks"][0]["block_id"], 0);
    assert_eq!(value["free_list"]["metadata_blocks"][0]["free_mask"], 3);
    assert_eq!(value["scope"]["catalog_parsed"], true);
    assert_eq!(value["scope"]["free_list_parsed"], true);
    assert_eq!(value["scope"]["checkpoint_metadata_parsed"], true);
}

#[test]
fn catalog_metadata_equality_and_differences_are_deterministic() {
    let table_pointer = u64::from(TEST_TABLE_SLOT) << 56;
    let catalog = build_catalog_payload(vec![
        build_schema_entry("main"),
        build_table_entry(
            "main",
            "users",
            &[("id", 13, 0), ("name", 25, 0)],
            table_pointer,
            3,
        ),
    ]);
    let free_a = build_free_list_payload(&[2, 5], &[(7, 3), (8, 2)], &[(0, 3), (1, 1)]);
    let free_b = build_free_list_payload(&[5, 2], &[(8, 2), (7, 3)], &[(1, 1), (0, 3)]);
    let bytes_a = build_catalog_file(64, Some(&catalog), Some(&free_a), Some(b"table-data"), 10);
    let bytes_b = build_catalog_file(64, Some(&catalog), Some(&free_b), Some(b"table-data"), 10);
    let value_a = parse_duckdb(&bytes_a).expect("valid fixture a");
    let value_a_again = parse_duckdb(&bytes_a).expect("valid fixture a again");
    let value_b = parse_duckdb(&bytes_b).expect("valid fixture b");
    assert_eq!(value_a, value_a_again);
    assert_eq!(value_a, value_b);

    let changed_catalog = build_catalog_payload(vec![
        build_schema_entry("main"),
        build_table_entry(
            "main",
            "users",
            &[("id", 14, 0), ("name", 25, 0)],
            table_pointer,
            4,
        ),
    ]);
    let bytes_changed = build_catalog_file(
        64,
        Some(&changed_catalog),
        Some(&free_b),
        Some(b"table-data"),
        10,
    );
    let value_changed = parse_duckdb(&bytes_changed).expect("valid changed fixture");
    assert_ne!(value_a, value_changed);
    assert_eq!(
        value_changed["catalog"]["tables"][0]["columns"][0]["logical_type"],
        "BIGINT"
    );
    assert_eq!(
        value_changed["catalog"]["tables"][0]["checkpoint"]["total_rows"],
        4
    );
}

#[test]
fn reports_absent_empty_and_unsupported_catalog_versions() {
    let (mut h1, h2) = valid_headers();
    h1[1] = 9;
    let header_only = build_duckdb(64, 0, "x", "y", h1, h2, 1, 16_384);
    let value = parse_duckdb(&header_only).expect("header-only fixture");
    assert_eq!(value["catalog"]["status"], "pointer_out_of_range");
    assert_eq!(value["catalog"]["parsed"], false);
    assert_eq!(value["scope"]["catalog_parsed"], false);
    assert_eq!(value["free_list"]["status"], "absent");

    let empty_catalog = build_catalog_payload(Vec::new());
    let empty_file = build_catalog_file(64, Some(&empty_catalog), None, None, 1);
    let empty_value = parse_duckdb(&empty_file).expect("empty catalog fixture");
    assert_eq!(empty_value["catalog"]["status"], "parsed");
    assert_eq!(empty_value["catalog"]["parsed"], true);
    assert_eq!(empty_value["catalog"]["entries_decoded"], 0);
    assert_eq!(
        empty_value["catalog"]["tables"]
            .as_array()
            .map(|items| items.len()),
        Some(0)
    );
    assert_eq!(empty_value["scope"]["catalog_parsed"], true);

    let table_pointer = u64::from(TEST_TABLE_SLOT) << 56;
    let catalog = build_catalog_payload(vec![
        build_schema_entry("main"),
        build_table_entry("main", "users", &[("id", 13, 0)], table_pointer, 1),
    ]);
    let old_version_file = build_catalog_file(63, Some(&catalog), None, Some(b"target"), 1);
    let old_version = parse_duckdb(&old_version_file).expect("old version metadata");
    assert_eq!(old_version["catalog"]["status"], "unsupported_version");
    assert_eq!(old_version["catalog"]["supported_version"], false);
    assert_eq!(old_version["catalog"]["parsed"], false);
    assert_eq!(old_version["scope"]["catalog_parsed"], false);

    let encrypted_free_list = build_free_list_payload(&[0], &[], &[(0, 1)]);
    let mut encrypted_file = build_catalog_file(
        64,
        Some(&catalog),
        Some(&encrypted_free_list),
        Some(b"target"),
        1,
    );
    write_u64(&mut encrypted_file, 20, 1);
    let encrypted_value =
        parse_duckdb(&encrypted_file).expect("encrypted metadata remains metadata-only");
    assert_eq!(encrypted_value["header"]["encrypted"], true);
    assert_eq!(
        encrypted_value["catalog"]["status"],
        "unsupported_encrypted"
    );
    assert_eq!(encrypted_value["catalog"]["parsed"], false);
    assert_eq!(
        encrypted_value["free_list"]["status"],
        "unsupported_encrypted"
    );
    assert_eq!(encrypted_value["free_list"]["parsed"], false);
}

#[test]
fn marks_partial_catalog_and_caps_explicitly() {
    let table_pointer = u64::from(TEST_TABLE_SLOT) << 56;
    let mut unsupported = Vec::new();
    write_field(&mut unsupported, 99);
    write_varint_u64(&mut unsupported, 3);
    let catalog = build_catalog_payload(vec![
        build_schema_entry("main"),
        build_table_entry("main", "users", &[("id", 13, 0)], table_pointer, 1),
        unsupported,
    ]);
    let file = build_catalog_file(64, Some(&catalog), None, Some(b"target"), 1);
    let value = parse_duckdb(&file).expect("partial catalog fixture");
    assert_eq!(value["catalog"]["status"], "partial");
    assert_eq!(value["catalog"]["parsed"], false);
    assert_eq!(value["catalog"]["truncated"], true);
    assert_eq!(
        value["catalog"]["truncation_reason"],
        "unsupported_entry_type"
    );
    assert_eq!(value["catalog"]["unsupported_entry_type"], 3);
    assert_eq!(value["catalog"]["declared_entry_count"], 3);
    assert_eq!(value["catalog"]["entries_decoded"], 2);
    assert_eq!(value["catalog"]["tables"][0]["name"], "users");
    assert_eq!(value["scope"]["catalog_parsed"], false);
    assert_eq!(value["scope"]["catalog_partial"], true);

    let wide_prefix = build_table_prefix_open("main", "wide", MAX_COLUMNS_PER_TABLE + 1);
    let wide_catalog = build_catalog_payload(vec![build_schema_entry("main"), wide_prefix]);
    let wide_file = build_catalog_file(64, Some(&wide_catalog), None, None, 1);
    let wide_value = parse_duckdb(&wide_file).expect("wide table cap fixture");
    assert_eq!(wide_value["catalog"]["status"], "partial");
    assert_eq!(wide_value["catalog"]["truncated"], true);
    assert_eq!(
        wide_value["catalog"]["truncation_reason"],
        format!("column_count_cap:{}", MAX_COLUMNS_PER_TABLE + 1)
    );
    assert_eq!(wide_value["catalog"]["tables"][0]["name"], "wide");
    assert_eq!(
        wide_value["catalog"]["tables"][0]["columns_truncated"],
        true
    );
    assert_eq!(
        wide_value["catalog"]["tables"][0]["columns_declared"],
        MAX_COLUMNS_PER_TABLE + 1
    );
    assert_eq!(
        wide_value["catalog"]["tables"][0]["columns"]
            .as_array()
            .map(|items| items.len()),
        Some(0)
    );

    let mut long_name_table = build_table_prefix_open("main", "long_col", 1);
    write_field(&mut long_name_table, 100);
    write_varint_u64(&mut long_name_table, MAX_STRING_BYTES + 1);
    let long_name_catalog =
        build_catalog_payload(vec![build_schema_entry("main"), long_name_table]);
    let long_name_file = build_catalog_file(64, Some(&long_name_catalog), None, None, 1);
    let long_name_value = parse_duckdb(&long_name_file).expect("string length cap fixture");
    assert_eq!(long_name_value["catalog"]["status"], "partial");
    assert_eq!(
        long_name_value["catalog"]["truncation_reason"],
        format!("string_length_cap:{}", MAX_STRING_BYTES + 1)
    );
    assert_eq!(
        long_name_value["catalog"]["tables"][0]["columns_truncated"],
        true
    );

    let mut capped_free_list = Vec::new();
    capped_free_list.extend_from_slice(&(MAX_FREE_LIST_ENTRIES + 1).to_le_bytes());
    let free_list_file = build_catalog_file(64, None, Some(&capped_free_list), None, 1);
    let free_list_value = parse_duckdb(&free_list_file).expect("free list cap fixture");
    assert_eq!(free_list_value["free_list"]["status"], "partial");
    assert_eq!(free_list_value["free_list"]["truncated"], true);
    assert_eq!(
        free_list_value["free_list"]["entry_count_declared"],
        MAX_FREE_LIST_ENTRIES + 1
    );
    assert_eq!(free_list_value["free_list"]["entries_truncated"], true);
    assert_eq!(
        free_list_value["free_list"]["truncation_reason"],
        format!("free_list_entry_count_cap:{}", MAX_FREE_LIST_ENTRIES + 1)
    );
}

#[test]
fn rejects_malformed_and_truncated_catalog_metadata() {
    let table_pointer = u64::from(TEST_TABLE_SLOT) << 56;
    let catalog = build_catalog_payload(vec![
        build_schema_entry("main"),
        build_table_entry("main", "users", &[("id", 13, 0)], table_pointer, 1),
    ]);
    let free_list = build_free_list_payload(&[0], &[], &[(0, 1)]);
    let good = build_catalog_file(64, Some(&catalog), Some(&free_list), Some(b"target"), 1);
    assert!(parse_duckdb(&good).is_ok());

    let mut bad_checksum = good.clone();
    let last = bad_checksum.len() - 1;
    bad_checksum[last] ^= 0x5A;
    assert!(parse_duckdb(&bad_checksum).is_err());

    let mut truncated_catalog = Vec::new();
    write_field(&mut truncated_catalog, 100);
    write_varint_u64(&mut truncated_catalog, 1);
    let truncated_file = build_catalog_file(64, Some(&truncated_catalog), None, None, 1);
    assert!(parse_duckdb(&truncated_file).is_err());

    let mut bad_top_field = Vec::new();
    write_field(&mut bad_top_field, 101);
    let bad_top_file = build_catalog_file(64, Some(&bad_top_field), None, None, 1);
    assert!(parse_duckdb(&bad_top_file).is_err());

    let bad_pointer_catalog = build_catalog_payload(vec![
        build_schema_entry("main"),
        build_table_entry("main", "users", &[("id", 13, 0)], 5, 1),
    ]);
    let bad_pointer_file = build_catalog_file(64, Some(&bad_pointer_catalog), None, None, 1);
    assert!(parse_duckdb(&bad_pointer_file).is_err());

    let long_name = "s".repeat(230);
    let long_catalog = build_catalog_payload(vec![build_schema_entry(&long_name)]);
    let mut cycle_block = metadata_block_with_links(TEST_BLOCK_ALLOC, &[(0, long_catalog, 0)]);
    let checksum = test_checksum(&cycle_block[8..]);
    cycle_block[0..8].copy_from_slice(&checksum.to_le_bytes());
    let cycle_file = build_catalog_file_with_block0(64, cycle_block);
    assert!(parse_duckdb(&cycle_file).is_err());

    let bad_free_list = build_free_list_payload(&[5], &[], &[]);
    let bad_free_file = build_catalog_file(64, None, Some(&bad_free_list), None, 1);
    assert!(parse_duckdb(&bad_free_file).is_err());
}
