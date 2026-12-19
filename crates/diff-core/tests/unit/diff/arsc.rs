//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

fn encode_utf8_length(out: &mut Vec<u8>, length: usize) {
    if length < 0x80 {
        out.push(length as u8);
    } else {
        assert!(length <= 0x7fff);
        out.push(0x80 | ((length >> 8) as u8));
        out.push((length & 0xff) as u8);
    }
}

fn encode_utf16_length(out: &mut Vec<u8>, length: usize) {
    if length < 0x8000 {
        out.extend_from_slice(&(length as u16).to_le_bytes());
    } else {
        out.extend_from_slice(&(0x8000 | ((length >> 16) as u16)).to_le_bytes());
        out.extend_from_slice(&((length & 0xffff) as u16).to_le_bytes());
    }
}

fn build_string_pool_with_encoding(strings: &[&str], utf8: bool) -> Vec<u8> {
    let header_size = 28usize;
    let mut offsets = Vec::new();
    let mut data = Vec::new();
    for string in strings {
        offsets.push(data.len() as u32);
        if utf8 {
            encode_utf8_length(&mut data, string.encode_utf16().count());
            encode_utf8_length(&mut data, string.len());
            data.extend_from_slice(string.as_bytes());
            data.push(0);
        } else {
            let units = string.encode_utf16().collect::<Vec<_>>();
            encode_utf16_length(&mut data, units.len());
            for unit in units {
                data.extend_from_slice(&unit.to_le_bytes());
            }
            data.extend_from_slice(&0u16.to_le_bytes());
        }
    }
    let strings_start = header_size + offsets.len() * 4;
    let size = strings_start + data.len();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(header_size as u16).to_le_bytes());
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(if utf8 { 0x100u32 } else { 0u32 }).to_le_bytes());
    out.extend_from_slice(&(strings_start as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for offset in offsets {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    out.extend_from_slice(&data);
    out
}

fn build_string_pool(strings: &[&str]) -> Vec<u8> {
    build_string_pool_with_encoding(strings, true)
}

fn build_utf16_string_pool(strings: &[&str]) -> Vec<u8> {
    build_string_pool_with_encoding(strings, false)
}

fn package(name: &str) -> Vec<u8> {
    let type_pool = build_string_pool(&["string"]);
    let key_pool = build_string_pool(&["app_name"]);
    let type_chunk = {
        let header_size = 84usize;
        let entry_count = 1usize;
        let entries_start = header_size + entry_count * 4;
        let entry = {
            let mut entry = Vec::new();
            entry.extend_from_slice(&8u16.to_le_bytes()); // entry size
            entry.extend_from_slice(&0u16.to_le_bytes()); // simple
            entry.extend_from_slice(&0u32.to_le_bytes()); // key index
            entry.extend_from_slice(&8u16.to_le_bytes()); // Res_value size
            entry.push(0); // res0
            entry.push(0x03); // string
            entry.extend_from_slice(&0u32.to_le_bytes()); // value string index
            entry
        };
        let size = entries_start + entry.len();
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(&RES_TABLE_TYPE_TYPE.to_le_bytes());
        out.extend_from_slice(&(header_size as u16).to_le_bytes());
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.push(1); // type id
        out.push(0); // flags
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entry_count as u32).to_le_bytes());
        out.extend_from_slice(&(entries_start as u32).to_le_bytes());
        let mut config = vec![0u8; 64];
        config[0..4].copy_from_slice(&64u32.to_le_bytes());
        out.extend_from_slice(&config);
        out.extend_from_slice(&0u32.to_le_bytes()); // entry offset
        out.extend_from_slice(&entry);
        out
    };

    let header_size = 288usize;
    let type_strings = header_size;
    let key_strings = type_strings + type_pool.len();
    let children_start = key_strings + key_pool.len();
    let size = children_start + type_chunk.len();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&RES_TABLE_PACKAGE_TYPE.to_le_bytes());
    out.extend_from_slice(&(header_size as u16).to_le_bytes());
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&0x7fu32.to_le_bytes());
    let mut encoded_name = Vec::new();
    for unit in name.encode_utf16() {
        encoded_name.extend_from_slice(&unit.to_le_bytes());
    }
    encoded_name.resize(256, 0);
    out.extend_from_slice(&encoded_name);
    out.extend_from_slice(&(type_strings as u32).to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(key_strings as u32).to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&type_pool);
    out.extend_from_slice(&key_pool);
    out.extend_from_slice(&type_chunk);
    out
}

fn table() -> Vec<u8> {
    table_with("Hello")
}

fn table_with(value: &str) -> Vec<u8> {
    let values = build_string_pool(&[value]);
    let package = package("com.example");
    let size = 12 + values.len() + package.len();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&RES_TABLE_TYPE.to_le_bytes());
    out.extend_from_slice(&12u16.to_le_bytes());
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&values);
    out.extend_from_slice(&package);
    out
}

#[test]
fn parses_package_type_config_and_string_value() {
    let parsed = parse(&table()).unwrap();
    let value = parsed["com.example/string/app_name/default"]
        .as_str()
        .expect("resource");
    assert_eq!(value, "0x7f010000 Hello");
}

fn write_apk(path: &std::path::Path, value: &str) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    writer
        .start_file("resources.arsc", zip::write::SimpleFileOptions::default())
        .unwrap();
    use std::io::Write as _;
    writer.write_all(&table_with(value)).unwrap();
    writer.finish().unwrap();
}

fn find_arsc(node: &crate::model::DiffNode) -> Option<&crate::model::DiffNode> {
    if node.label.ends_with("resources.arsc") {
        return Some(node);
    }
    match &node.body {
        crate::model::DiffBody::Archive(archive) => archive.entries.iter().find_map(find_arsc),
        _ => None,
    }
}

fn simple_entry() -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend_from_slice(&8u16.to_le_bytes()); // entry size
    entry.extend_from_slice(&0u16.to_le_bytes()); // simple
    entry.extend_from_slice(&0u32.to_le_bytes()); // key index
    entry.extend_from_slice(&8u16.to_le_bytes()); // Res_value size
    entry.push(0);
    entry.push(0x10); // integer
    entry.extend_from_slice(&42u32.to_le_bytes());
    entry
}

fn complex_entry(map_entries: usize) -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend_from_slice(&16u16.to_le_bytes()); // entry size
    entry.extend_from_slice(&RES_TABLE_ENTRY_FLAG_COMPLEX.to_le_bytes());
    entry.extend_from_slice(&0u32.to_le_bytes()); // key index
    entry.extend_from_slice(&0u32.to_le_bytes()); // parent
    entry.extend_from_slice(&(map_entries as u32).to_le_bytes());
    for index in 0..map_entries {
        entry.extend_from_slice(&(index as u32).to_le_bytes()); // name
        entry.extend_from_slice(&8u16.to_le_bytes()); // Res_value size
        entry.push(0);
        entry.push(0x10); // integer
        entry.extend_from_slice(&(index as u32).to_le_bytes());
    }
    entry
}

fn compact_entry(key_index: u16, data_type: u8, data: u32) -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend_from_slice(&key_index.to_le_bytes()); // compact key index
    let flags = RES_TABLE_ENTRY_FLAG_COMPACT | ((u16::from(data_type)) << 8);
    entry.extend_from_slice(&flags.to_le_bytes());
    entry.extend_from_slice(&data.to_le_bytes());
    entry
}

fn type_chunk_with_entry_and_type(entry: &[u8], entry_offset: u32, type_id: u8) -> Vec<u8> {
    let header_size = 24usize;
    let entries_start = header_size + 4;
    let size = entries_start + entry.len();
    let mut out = vec![0u8; header_size];
    out[0..2].copy_from_slice(&RES_TABLE_TYPE_TYPE.to_le_bytes());
    out[2..4].copy_from_slice(&(header_size as u16).to_le_bytes());
    out[4..8].copy_from_slice(&(size as u32).to_le_bytes());
    out[8] = type_id; // type id
    out[12..16].copy_from_slice(&1u32.to_le_bytes()); // entry count
    out[16..20].copy_from_slice(&(entries_start as u32).to_le_bytes());
    out.extend_from_slice(&entry_offset.to_le_bytes());
    out.extend_from_slice(entry);
    out
}

fn type_chunk_with_entry(entry: &[u8], entry_offset: u32) -> Vec<u8> {
    type_chunk_with_entry_and_type(entry, entry_offset, 1)
}

fn parse_type_resources(
    bytes: &[u8],
    end: usize,
    type_id_offset: u32,
    value_strings: &[String],
) -> Result<BTreeMap<String, Value>, String> {
    let mut resources = BTreeMap::new();
    parse_type(
        bytes,
        Chunk {
            start: 0,
            kind: RES_TABLE_TYPE_TYPE,
            header_size: 24,
            end,
        },
        0x7f,
        type_id_offset,
        "com.example",
        &["string".to_string()],
        &["app_name".to_string()],
        value_strings,
        &mut resources,
    )?;
    Ok(resources)
}

fn parse_single_type(bytes: &[u8], end: usize) -> Result<(), String> {
    parse_type_resources(bytes, end, 0, &[]).map(|_| ())
}

#[test]
fn type_entry_must_start_inside_the_type_chunk() {
    let entry = simple_entry();
    let mut bytes = type_chunk_with_entry(&entry, entry.len() as u32);
    let end = bytes.len();
    // A following chunk contains a perfectly valid entry; the parser must not
    // follow an out-of-range offset into it.
    bytes.extend_from_slice(&entry);
    let error = parse_single_type(&bytes, end).unwrap_err();
    assert!(error.contains("entry header exceeds type chunk"), "{error}");
}

#[test]
fn simple_value_must_end_inside_the_type_chunk() {
    let entry = simple_entry();
    let mut bytes = type_chunk_with_entry(&entry[..12], 0);
    let end = bytes.len();
    // The remaining four value bytes live in a following chunk.
    bytes.extend_from_slice(&entry[12..]);
    let error = parse_single_type(&bytes, end).unwrap_err();
    assert!(error.contains("simple value exceeds type chunk"), "{error}");
}

#[test]
fn complex_entry_map_must_end_inside_the_type_chunk() {
    let entry = complex_entry(2);
    let mut bytes = type_chunk_with_entry(&entry[..28], 0);
    let end = bytes.len();
    // The second map entry lives in a following chunk.
    bytes.extend_from_slice(&entry[28..]);
    let error = parse_single_type(&bytes, end).unwrap_err();
    assert!(
        error.contains("complex entry map exceeds type chunk"),
        "{error}"
    );
}

#[test]
fn string_table_strings_are_limited_to_their_own_pool() {
    let bytes = build_string_pool(&["hello"]);
    // Header (28) plus one offset (4) plus the length byte and first character.
    let end = 28 + 4 + 2;
    let error = string_pool(
        &bytes,
        Chunk {
            start: 0,
            kind: RES_STRING_POOL_TYPE,
            header_size: 28,
            end,
        },
    )
    .unwrap_err();
    assert!(error.contains("truncated UTF-8 string"), "{error}");
}

#[test]
fn decodes_utf8_and_utf16_string_pools() {
    let long = format!("{}é", "x".repeat(130));
    let expected = vec![
        "Hello".to_string(),
        "café".to_string(),
        "你好".to_string(),
        long,
    ];
    let expected_refs = expected.iter().map(String::as_str).collect::<Vec<_>>();

    let utf8 = build_string_pool(&expected_refs);
    let decoded_utf8 = string_pool(
        &utf8,
        Chunk {
            start: 0,
            kind: RES_STRING_POOL_TYPE,
            header_size: 28,
            end: utf8.len(),
        },
    )
    .unwrap();
    assert_eq!(decoded_utf8, expected);

    let utf16 = build_utf16_string_pool(&expected_refs);
    let decoded_utf16 = string_pool(
        &utf16,
        Chunk {
            start: 0,
            kind: RES_STRING_POOL_TYPE,
            header_size: 28,
            end: utf16.len(),
        },
    )
    .unwrap();
    assert_eq!(decoded_utf16, expected);
}

#[test]
fn rejects_short_and_non_pool_string_chunks() {
    let bytes = build_string_pool(&["hello"]);
    let short = string_pool(
        &bytes,
        Chunk {
            start: 0,
            kind: RES_STRING_POOL_TYPE,
            header_size: 24,
            end: bytes.len(),
        },
    )
    .unwrap_err();
    assert!(short.contains("string pool header is too small"), "{short}");

    let wrong_kind = string_pool(
        &bytes,
        Chunk {
            start: 0,
            kind: RES_TABLE_TYPE_TYPE,
            header_size: 28,
            end: bytes.len(),
        },
    )
    .unwrap_err();
    assert!(wrong_kind.contains("not a string pool"), "{wrong_kind}");
}

#[test]
fn compact_entries_decode_type_key_and_value() {
    let integer = compact_entry(0, 0x10, 42);
    let bytes = type_chunk_with_entry(&integer, 0);
    let end = bytes.len();
    let resources = parse_type_resources(&bytes, end, 0, &[]).unwrap();
    assert_eq!(
        resources["com.example/string/app_name/default"].as_str(),
        Some("0x7f010000 42")
    );

    let string = compact_entry(0, 0x03, 0);
    let bytes = type_chunk_with_entry(&string, 0);
    let end = bytes.len();
    let resources = parse_type_resources(&bytes, end, 0, &["compact value".to_string()]).unwrap();
    assert_eq!(
        resources["com.example/string/app_name/default"].as_str(),
        Some("0x7f010000 compact value")
    );
}

#[test]
fn type_id_offset_shifts_type_names_without_changing_resource_type_id() {
    let bytes = type_chunk_with_entry_and_type(&simple_entry(), 0, 2);
    let end = bytes.len();
    let resources = parse_type_resources(&bytes, end, 1, &[]).unwrap();
    assert_eq!(
        resources["com.example/string/app_name/default"].as_str(),
        Some("0x7f020000 42")
    );
}

#[test]
fn config_key_decodes_packed_locale_and_input_flags() {
    let mut config = vec![0u8; 64];
    config[0..4].copy_from_slice(&64u32.to_le_bytes());
    config[8] = 0xad; // "fil" (packed three-letter language)
    config[9] = 0x05;
    config[10] = 0xa4; // "419" (packed three-letter region)
    config[11] = 0x24;
    config[18] = 0x03; // keysHidden/navHidden
    assert_eq!(config_key(&config), "lang=fil,country=419,input_flags=3");

    let mut two_letter = vec![0u8; 64];
    two_letter[0..4].copy_from_slice(&64u32.to_le_bytes());
    two_letter[8] = b'e';
    two_letter[9] = b'n';
    two_letter[10] = b'U';
    two_letter[11] = b'S';
    assert_eq!(config_key(&two_letter), "lang=en,country=US");

    let mut default = vec![0u8; 64];
    default[0..4].copy_from_slice(&64u32.to_le_bytes());
    assert_eq!(config_key(&default), "default");
    let mut with_flags = default;
    with_flags[18] = 0x03;
    assert_ne!(config_key(&with_flags), "default");
}

#[test]
fn distinguishes_null_and_empty_values() {
    let value = |data_type: u8, data: u32| {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&8u16.to_le_bytes());
        bytes.push(0);
        bytes.push(data_type);
        bytes.extend_from_slice(&data.to_le_bytes());
        bytes
    };
    let null = value(0x00, 0);
    let empty = value(0x00, 1);
    assert_eq!(simple_value(&null, 0, null.len(), &[]).unwrap(), "null");
    assert_eq!(
        simple_value(&empty, 0, empty.len(), &[]).unwrap(),
        "null(empty)"
    );
}

#[test]
fn complex_entries_validate_entry_size_and_map_value_bounds() {
    let mut undersized = complex_entry(1);
    undersized[0..2].copy_from_slice(&8u16.to_le_bytes());
    let bytes = type_chunk_with_entry(&undersized, 0);
    let end = bytes.len();
    let error = parse_single_type(&bytes, end).unwrap_err();
    assert!(error.contains("complex entry size is too small"), "{error}");

    let mut oversized_value = complex_entry(2);
    oversized_value[20..22].copy_from_slice(&12u16.to_le_bytes());
    let bytes = type_chunk_with_entry(&oversized_value, 0);
    let end = bytes.len();
    let error = parse_single_type(&bytes, end).unwrap_err();
    assert!(error.contains("simple value exceeds type chunk"), "{error}");
}

#[test]
fn rejects_table_with_short_header() {
    let bytes = [0x02, 0x00, 0x08, 0x00, 0x08, 0x00, 0x00, 0x00];
    let error = parse(&bytes).unwrap_err();
    assert!(error.contains("table header is too small"), "{error}");
}

#[test]
fn rejects_package_type_strings_chunk_that_is_not_a_string_pool() {
    let mut bytes = table();
    let values_len = build_string_pool(&["Hello"]).len();
    let package_start = 12 + values_len;
    let type_pool_len = build_string_pool(&["string"]).len();
    let key_pool_len = build_string_pool(&["app_name"]).len();
    let type_chunk_offset = 288 + type_pool_len + key_pool_len;
    bytes[package_start + 268..package_start + 272]
        .copy_from_slice(&(type_chunk_offset as u32).to_le_bytes());
    let error = parse(&bytes).unwrap_err();
    assert!(
        error.contains("type strings chunk is not a string pool"),
        "{error}"
    );
}

#[test]
fn engine_compares_apk_resources_semantically() {
    let directory = tempfile::tempdir().unwrap();
    let left = directory.path().join("left.zip");
    let right = directory.path().join("right.zip");
    write_apk(&left, "Hello");
    write_apk(&right, "World");
    let engine = crate::engine::DiffEngine::new(crate::engine::DiffOptions::default());
    let report = engine.compare(&left, &right).unwrap();
    let node = find_arsc(&report.root).expect("resources.arsc node");
    assert_eq!(node.status, crate::model::DiffStatus::Different);
    let crate::model::DiffBody::Structured(diff) = &node.body else {
        panic!("expected semantic ARSC diff, got {:?}", node.body);
    };
    assert!(
        diff.changes
            .iter()
            .any(|change| change.path.contains("app_name")),
        "{:?}",
        diff.changes
    );
}
