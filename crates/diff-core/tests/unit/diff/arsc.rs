//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

fn build_string_pool(strings: &[&str]) -> Vec<u8> {
    let header_size = 28usize;
    let mut offsets = Vec::new();
    let mut data = Vec::new();
    for string in strings {
        offsets.push(data.len() as u32);
        data.push(string.len() as u8);
        data.extend_from_slice(string.as_bytes());
        data.push(0);
    }
    let strings_start = header_size + offsets.len() * 4;
    let size = strings_start + data.len();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(header_size as u16).to_le_bytes());
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0x100u32.to_le_bytes());
    out.extend_from_slice(&(strings_start as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for offset in offsets {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    out.extend_from_slice(&data);
    out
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

fn type_chunk_with_entry(entry: &[u8], entry_offset: u32) -> Vec<u8> {
    let header_size = 24usize;
    let entries_start = header_size + 4;
    let size = entries_start + entry.len();
    let mut out = vec![0u8; header_size];
    out[0..2].copy_from_slice(&RES_TABLE_TYPE_TYPE.to_le_bytes());
    out[2..4].copy_from_slice(&(header_size as u16).to_le_bytes());
    out[4..8].copy_from_slice(&(size as u32).to_le_bytes());
    out[8] = 1; // type id
    out[12..16].copy_from_slice(&1u32.to_le_bytes()); // entry count
    out[16..20].copy_from_slice(&(entries_start as u32).to_le_bytes());
    out.extend_from_slice(&entry_offset.to_le_bytes());
    out.extend_from_slice(entry);
    out
}

fn parse_single_type(bytes: &[u8], end: usize) -> Result<(), String> {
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
        0,
        "com.example",
        &["string".to_string()],
        &["app_name".to_string()],
        &[],
        &mut resources,
    )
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
