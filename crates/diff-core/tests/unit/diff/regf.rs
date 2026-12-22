//! Unit tests for the Windows Registry hive (REGF) parser with synthesized hives.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use crate::detect::detect_bytes;
use crate::model::FileKind;

fn put16(buf: &mut [u8], pos: usize, value: u16) {
    buf[pos..pos + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(buf: &mut [u8], pos: usize, value: u32) {
    buf[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(buf: &mut [u8], pos: usize, value: u64) {
    buf[pos..pos + 8].copy_from_slice(&value.to_le_bytes());
}

fn utf16le(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

struct HiveBuilder {
    data: Vec<u8>,
}

impl HiveBuilder {
    fn new() -> Self {
        let mut data = vec![0u8; 32];
        data[0..4].copy_from_slice(b"hbin");
        put32(&mut data, 4, 0);
        put32(&mut data, 8, 4096);
        Self { data }
    }

    fn next_offset(&self) -> u32 {
        self.data.len() as u32
    }

    fn alloc(&mut self, payload: &[u8]) -> u32 {
        let start = self.data.len();
        let total = (4 + payload.len() + 7) & !7;
        let mut cell = vec![0u8; total];
        let size = -(total as i32);
        cell[0..4].copy_from_slice(&size.to_le_bytes());
        cell[4..4 + payload.len()].copy_from_slice(payload);
        self.data.extend_from_slice(&cell);
        start as u32
    }

    fn patch_u32(&mut self, pos: usize, value: u32) {
        put32(&mut self.data, pos, value);
    }

    fn finish(mut self, root_offset: u32) -> Vec<u8> {
        let remaining = 4096usize.saturating_sub(self.data.len());
        if remaining >= 8 {
            let mut filler = vec![0u8; remaining];
            filler[0..4].copy_from_slice(&(remaining as i32).to_le_bytes());
            self.data.extend_from_slice(&filler);
        }
        let mut file = vec![0u8; 4096 + 4096];
        file[0..4].copy_from_slice(b"regf");
        put32(&mut file, 0x04, 7);
        put32(&mut file, 0x08, 7);
        put64(&mut file, 0x0C, 116_444_736_000_000_000);
        put32(&mut file, 0x14, 1);
        put32(&mut file, 0x18, 5);
        put32(&mut file, 0x1C, 0);
        put32(&mut file, 0x20, 1);
        put32(&mut file, 0x24, root_offset);
        put32(&mut file, 0x28, 4096);
        put32(&mut file, 0x2C, 1);
        let name = utf16le("SYSTEM");
        file[0x30..0x30 + name.len()].copy_from_slice(&name);
        put32(&mut file, 0x90, 0);
        let mut checksum = 0u32;
        for chunk in file[..0x1FC].as_chunks::<4>().0 {
            checksum ^= u32::from_le_bytes(*chunk);
        }
        put32(&mut file, 0x1FC, checksum);
        file[4096..8192].copy_from_slice(&self.data);
        file
    }
}

struct Node {
    name: String,
    compressed: bool,
    flags: u16,
    values: Vec<(String, u32, Vec<u8>)>,
    children: Vec<Node>,
    security_offset: u32,
}

impl Node {
    fn new(name: &str, compressed: bool) -> Self {
        Self {
            name: name.to_string(),
            compressed,
            flags: if compressed { 0x0020 } else { 0 },
            values: Vec::new(),
            children: Vec::new(),
            security_offset: u32::MAX,
        }
    }

    fn with_flags(mut self, flags: u16) -> Self {
        self.flags = flags;
        self
    }

    fn with_security(mut self, offset: u32) -> Self {
        self.security_offset = offset;
        self
    }

    fn value(mut self, name: &str, type_id: u32, data: &[u8]) -> Self {
        self.values.push((name.to_string(), type_id, data.to_vec()));
        self
    }

    fn child(mut self, child: Node) -> Self {
        self.children.push(child);
        self
    }
}

fn alloc_value(
    builder: &mut HiveBuilder,
    name: &str,
    compressed: bool,
    type_id: u32,
    data: &[u8],
) -> u32 {
    let name_bytes = if compressed {
        name.as_bytes().to_vec()
    } else {
        utf16le(name)
    };
    let (raw_len, data_field) = if data.len() <= 4 {
        let mut inline = [0u8; 4];
        inline[..data.len()].copy_from_slice(data);
        (
            0x8000_0000u32 | data.len() as u32,
            u32::from_le_bytes(inline),
        )
    } else {
        let offset = builder.alloc(data);
        (data.len() as u32, offset)
    };
    let mut payload = vec![0u8; 20 + name_bytes.len()];
    payload[0..2].copy_from_slice(b"vk");
    put16(&mut payload, 2, name_bytes.len() as u16);
    put32(&mut payload, 4, raw_len);
    put32(&mut payload, 8, data_field);
    put32(&mut payload, 12, type_id);
    put16(&mut payload, 16, if compressed { 1 } else { 0 });
    payload[20..].copy_from_slice(&name_bytes);
    builder.alloc(&payload)
}

fn alloc_subkey_list(builder: &mut HiveBuilder, offsets: &[u32], use_ri: bool) -> u32 {
    if use_ri {
        let mut list_cells = Vec::new();
        for &offset in offsets {
            let mut data = Vec::new();
            data.extend_from_slice(b"li");
            data.extend_from_slice(&1u16.to_le_bytes());
            data.extend_from_slice(&offset.to_le_bytes());
            list_cells.push(builder.alloc(&data));
        }
        let mut data = Vec::new();
        data.extend_from_slice(b"ri");
        data.extend_from_slice(&(list_cells.len() as u16).to_le_bytes());
        for list in list_cells {
            data.extend_from_slice(&list.to_le_bytes());
        }
        builder.alloc(&data)
    } else {
        let mut data = Vec::new();
        data.extend_from_slice(b"lf");
        data.extend_from_slice(&(offsets.len() as u16).to_le_bytes());
        for &offset in offsets {
            data.extend_from_slice(&offset.to_le_bytes());
            data.extend_from_slice(&0u32.to_le_bytes());
        }
        builder.alloc(&data)
    }
}

fn build_node(builder: &mut HiveBuilder, node: &Node, timestamp: u64) -> u32 {
    let mut child_offsets = Vec::new();
    for child in &node.children {
        child_offsets.push(build_node(builder, child, timestamp));
    }
    let mut value_offsets = Vec::new();
    for (name, type_id, data) in &node.values {
        value_offsets.push(alloc_value(builder, name, node.compressed, *type_id, data));
    }
    let value_list_offset = if value_offsets.is_empty() {
        u32::MAX
    } else {
        let mut list = Vec::new();
        for offset in &value_offsets {
            list.extend_from_slice(&offset.to_le_bytes());
        }
        builder.alloc(&list)
    };
    let subkey_list_offset = if child_offsets.is_empty() {
        u32::MAX
    } else {
        alloc_subkey_list(builder, &child_offsets, node.children.len() > 1)
    };
    let name_bytes = if node.compressed {
        node.name.as_bytes().to_vec()
    } else {
        utf16le(&node.name)
    };
    let mut payload = vec![0u8; 76 + name_bytes.len()];
    payload[0..2].copy_from_slice(b"nk");
    put16(&mut payload, 2, node.flags);
    put64(&mut payload, 4, timestamp);
    put32(&mut payload, 12, 0x10);
    put32(&mut payload, 16, u32::MAX);
    put32(&mut payload, 20, child_offsets.len() as u32);
    put32(&mut payload, 24, 0);
    put32(&mut payload, 28, subkey_list_offset);
    put32(&mut payload, 32, u32::MAX);
    put32(&mut payload, 36, value_offsets.len() as u32);
    put32(&mut payload, 40, value_list_offset);
    put32(&mut payload, 44, node.security_offset);
    put32(&mut payload, 48, u32::MAX);
    put16(&mut payload, 72, name_bytes.len() as u16);
    put16(&mut payload, 74, 0);
    payload[76..].copy_from_slice(&name_bytes);
    let offset = builder.alloc(&payload);
    for child_offset in child_offsets {
        builder.patch_u32(child_offset as usize + 4 + 16, offset);
    }
    offset
}

fn build_security_cell(builder: &mut HiveBuilder) -> u32 {
    let descriptor = [0x01u8, 0x00, 0x04, 0x80, 0x00, 0x00, 0x00, 0x00];
    let mut payload = vec![0u8; 20 + descriptor.len()];
    payload[0..2].copy_from_slice(b"sk");
    put32(&mut payload, 12, 2);
    put32(&mut payload, 16, descriptor.len() as u32);
    payload[20..].copy_from_slice(&descriptor);
    builder.alloc(&payload)
}

fn build_sample_hive() -> Vec<u8> {
    let mut builder = HiveBuilder::new();
    let security = build_security_cell(&mut builder);
    let timestamp = 116_444_736_000_000_000;
    let root = Node::new("ROOT", true)
        .with_flags(0x002C)
        .with_security(security)
        .value("Default", 1, &utf16le("hello\0"))
        .value("", 4, &0x1234_5678u32.to_le_bytes())
        .child(
            Node::new("Software", true)
                .value("Version", 4, &5u32.to_le_bytes())
                .value("Multi", 7, &utf16le("one\0two\0\0"))
                .child(
                    Node::new("Microsoft", true)
                        .value("Bin", 3, &[1, 2, 3, 4, 5, 6])
                        .value("Q", 11, &0x0102_0304_0506_0708u64.to_le_bytes()),
                ),
        )
        .child(Node::new("Ünicode", false).value("Empty", 1, &[]).value(
            "Path",
            2,
            &utf16le("%SystemRoot%\\system32\0"),
        ));
    let root_offset = build_node(&mut builder, &root, timestamp);
    builder.finish(root_offset)
}

fn key_by_path<'a>(value: &'a Value, path: &str) -> &'a Value {
    value["keys"]
        .as_array()
        .expect("keys array")
        .iter()
        .find(|key| key["path"].as_str() == Some(path))
        .unwrap_or_else(|| panic!("missing key {path}"))
}

fn value_by_name<'a>(key: &'a Value, name: &str) -> &'a Value {
    key["values"]
        .as_array()
        .expect("values array")
        .iter()
        .find(|value| value["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("missing value {name}"))
}

#[test]
fn parses_nested_hive_keys_values_security_and_header() {
    let hive = build_sample_hive();
    let value = parse_regf_hive(&hive).expect("valid hive");
    assert_eq!(value["format"], "regf");
    assert_eq!(value["header"]["signature"], "regf");
    assert_eq!(value["header"]["primary_sequence"], 7);
    assert_eq!(value["header"]["secondary_sequence"], 7);
    assert_eq!(value["header"]["sequence_consistent"], true);
    assert_eq!(value["header"]["version"], "1.5");
    assert_eq!(value["header"]["file_name"], "SYSTEM");
    assert_eq!(value["header"]["last_written"], "1970-01-01T00:00:00Z");
    assert_eq!(value["header"]["checksum_valid"], true);
    assert_eq!(value["header"]["file_type_label"], "primary");
    assert_eq!(value["header"]["file_format_label"], "direct-memory-load");
    assert_eq!(value["summary"]["key_count"], 4);
    assert_eq!(value["summary"]["value_count"], 8);
    assert_eq!(value["summary"]["cycles_detected"], 0);
    assert_eq!(value["summary"]["truncated"], false);

    let keys = value["keys"].as_array().expect("keys");
    let paths: Vec<&str> = keys.iter().filter_map(|key| key["path"].as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "ROOT",
            "ROOT\\Software",
            "ROOT\\Software\\Microsoft",
            "ROOT\\Ünicode"
        ]
    );

    let root = key_by_path(&value, "ROOT");
    assert_eq!(root["name"], "ROOT");
    assert_eq!(root["subkey_count"], 2);
    assert_eq!(root["value_count"], 2);
    assert_eq!(root["access_bits"], 0x10);
    assert_eq!(root["last_written"], "1970-01-01T00:00:00Z");
    assert_eq!(root["security"]["reference_count"], 2);
    assert_eq!(root["security"]["descriptor_size"], 8);
    assert_eq!(
        root["security"]["descriptor_sha256"],
        sha256_hex(&[0x01u8, 0x00, 0x04, 0x80, 0x00, 0x00, 0x00, 0x00])
    );
    let mut subkeys: Vec<&str> = root["subkeys"]
        .as_array()
        .expect("subkeys")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    subkeys.sort_unstable();
    assert_eq!(subkeys, vec!["Software", "Ünicode"]);

    let default_value = value_by_name(root, "Default");
    assert_eq!(default_value["type"], 1);
    assert_eq!(default_value["type_name"], "REG_SZ");
    assert_eq!(default_value["data"], "hello");
    assert_eq!(default_value["inline"], false);
    assert_eq!(default_value["size"], 12);

    let dword_default = value_by_name(root, "");
    assert_eq!(dword_default["type"], 4);
    assert_eq!(dword_default["type_name"], "REG_DWORD");
    assert_eq!(dword_default["data"], 0x1234_5678u32);
    assert_eq!(dword_default["inline"], true);

    let software = key_by_path(&value, "ROOT\\Software");
    assert_eq!(value_by_name(software, "Version")["data"], 5);
    let multi = value_by_name(software, "Multi");
    assert_eq!(multi["type"], 7);
    assert_eq!(multi["type_name"], "REG_MULTI_SZ");
    assert_eq!(multi["data"], serde_json::json!(["one", "two"]));
    assert_eq!(software["values"].as_array().map(Vec::len), Some(2));

    let microsoft = key_by_path(&value, "ROOT\\Software\\Microsoft");
    let binary = value_by_name(microsoft, "Bin");
    assert_eq!(binary["type"], 3);
    assert_eq!(binary["type_name"], "REG_BINARY");
    assert_eq!(binary["data"]["size"], 6);
    assert_eq!(binary["data"]["hex_preview"], "010203040506");
    assert_eq!(binary["data"]["sha256"], sha256_hex(&[1, 2, 3, 4, 5, 6]));
    let qword = value_by_name(microsoft, "Q");
    assert_eq!(qword["type"], 11);
    assert_eq!(qword["type_name"], "REG_QWORD");
    assert_eq!(qword["data"], 0x0102_0304_0506_0708u64);
    assert!(microsoft["parent_offset"].as_u64().is_some());

    let unicode = key_by_path(&value, "ROOT\\Ünicode");
    assert_eq!(unicode["name"], "Ünicode");
    assert_eq!(value_by_name(unicode, "Empty")["data"], "");
    let path = value_by_name(unicode, "Path");
    assert_eq!(path["type"], 2);
    assert_eq!(path["type_name"], "REG_EXPAND_SZ");
    assert_eq!(path["data"], "%SystemRoot%\\system32");

    let first = serde_json::to_string(&value).expect("serialize");
    let second =
        serde_json::to_string(&parse_regf_hive(&hive).expect("valid hive")).expect("serialize");
    assert_eq!(first, second);
}

#[test]
fn detects_and_reports_bad_header_checksum_without_rejecting() {
    let mut hive = build_sample_hive();
    // Flip a reserved byte inside the checksummed header area.
    hive[0x100] ^= 0xFF;
    let value = parse_regf_hive(&hive).expect("checksum mismatch is reported, not fatal");
    assert_eq!(value["header"]["checksum_valid"], false);
    assert_ne!(
        value["header"]["checksum_stored"],
        value["header"]["checksum_computed"]
    );
}

#[test]
fn detects_key_cycles_iteratively() {
    let mut builder = HiveBuilder::new();
    let list_offset = builder.next_offset();
    let list_cell_size = 16usize;
    let root_offset = list_offset + list_cell_size as u32;
    let mut list = Vec::new();
    list.extend_from_slice(b"lf");
    list.extend_from_slice(&1u16.to_le_bytes());
    list.extend_from_slice(&root_offset.to_le_bytes());
    list.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(builder.alloc(&list), list_offset);

    let name = b"LOOP";
    let mut payload = vec![0u8; 76 + name.len()];
    payload[0..2].copy_from_slice(b"nk");
    put16(&mut payload, 2, 0x20);
    put32(&mut payload, 16, u32::MAX);
    put32(&mut payload, 20, 1);
    put32(&mut payload, 28, list_offset);
    put32(&mut payload, 44, u32::MAX);
    put32(&mut payload, 48, u32::MAX);
    put16(&mut payload, 72, name.len() as u16);
    payload[76..].copy_from_slice(name);
    assert_eq!(builder.alloc(&payload), root_offset);
    let hive = builder.finish(root_offset);

    let value = parse_regf_hive(&hive).expect("cycle is bounded");
    assert_eq!(value["summary"]["key_count"], 1);
    assert!(value["summary"]["cycles_detected"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(value["keys"][0]["path"], "LOOP");
}

#[test]
fn rejects_malformed_and_truncated_hives() {
    assert!(parse_regf_hive(&[]).is_err());
    assert!(parse_regf_hive(&vec![0u8; 4095]).is_err());
    let mut bad_magic = build_sample_hive();
    bad_magic[0..4].copy_from_slice(b"bad!");
    let error = parse_regf_hive(&bad_magic).expect_err("bad signature");
    assert!(error.contains("signature"), "{error}");

    let mut bad_version = build_sample_hive();
    put32(&mut bad_version, 0x14, 2);
    let error = parse_regf_hive(&bad_version).expect_err("unsupported version");
    assert!(error.contains("version"), "{error}");

    let valid = build_sample_hive();
    let truncated = &valid[..4096 + 100];
    let error = parse_regf_hive(truncated).expect_err("truncated hive data");
    assert!(
        error.contains("truncated") || error.contains("hbin"),
        "{error}"
    );

    let mut bad_hbin = valid.clone();
    bad_hbin[4096..4100].copy_from_slice(b"xxxx");
    let error = parse_regf_hive(&bad_hbin).expect_err("bad hbin signature");
    assert!(error.contains("hbin signature"), "{error}");

    let mut bad_cell = valid.clone();
    put32(&mut bad_cell, 4096 + 32, 0);
    let error = parse_regf_hive(&bad_cell).expect_err("invalid cell size");
    assert!(error.contains("cell size"), "{error}");

    let mut bad_subkey_list = valid.clone();
    put32(&mut bad_subkey_list, 0x24, 0);
    let error = parse_regf_hive(&bad_subkey_list).expect_err("root offset into hbin header");
    assert!(
        error.contains("hbin header") || error.contains("cell"),
        "{error}"
    );
}

#[test]
fn detects_regf_by_magic_with_extension_validation_fallback() {
    let hive = build_sample_hive();
    assert_eq!(detect_bytes("SYSTEM.hiv", &hive), FileKind::Regf);
    assert_eq!(detect_bytes("unknown.bin", &hive), FileKind::Regf);
    assert_eq!(detect_bytes("hive.reg", &hive), FileKind::Regf);
    assert_eq!(detect_bytes("truncated.hiv", b"regf"), FileKind::Regf);
    assert_eq!(
        detect_bytes(
            "export.reg",
            b"Windows Registry Editor Version 5.00\r\n\r\n[HKEY_LOCAL_MACHINE\\Software]\r\n"
        ),
        FileKind::Text
    );
    assert_ne!(
        detect_bytes("not-a-hive.hiv", b"plain text content"),
        FileKind::Regf
    );
}

#[test]
fn regf_survives_generic_malformed_corpus() {
    let seed = build_sample_hive();
    malicious::audit_parser("regf", &seed, &[], parse_regf_hive);
}
