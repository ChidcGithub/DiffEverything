//! Unit tests for the Windows Installer `.msi` parser.
use super::*;
use crate::diff::cfb::tests::build_cfb;
use encoding_rs::WINDOWS_1252;
use std::collections::BTreeMap;

const STRING_KEY: u32 = 0x0940 | 0x2000;
const STRING_PLAIN: u32 = 0x0940;
const INT2: u32 = 0x0102;
const INT2_KEY: u32 = 0x2102;
const INT2_NULLABLE: u32 = 0x1102;
const BINARY_FLAGS: u32 = 0x0900;

#[derive(Clone)]
enum TestCell<'a> {
    Str(&'a str),
    Int(i32),
    NullInt,
    Binary(u16),
}

struct TestStrings {
    ids: BTreeMap<String, u32>,
    entries: Vec<Vec<u8>>,
}

impl TestStrings {
    fn new() -> Self {
        Self {
            ids: BTreeMap::new(),
            entries: Vec::new(),
        }
    }

    fn intern(&mut self, value: &str) -> u32 {
        if value.is_empty() {
            return 0;
        }
        if let Some(id) = self.ids.get(value) {
            return *id;
        }
        let id = (self.entries.len() + 1) as u32;
        self.ids.insert(value.to_string(), id);
        self.entries.push(WINDOWS_1252.encode(value).0.into_owned());
        id
    }

    fn finish(self, long_refs: bool) -> (Vec<u8>, Vec<u8>) {
        let mut pool = Vec::new();
        pool.extend_from_slice(&1252u16.to_le_bytes());
        pool.extend_from_slice(&(if long_refs { 0x8000u16 } else { 0 }).to_le_bytes());
        let mut data = Vec::new();
        for entry in self.entries {
            pool.extend_from_slice(&(entry.len() as u16).to_le_bytes());
            pool.extend_from_slice(&1u16.to_le_bytes());
            data.extend_from_slice(&entry);
        }
        (pool, data)
    }
}

fn is_binary_type(raw_type: u32) -> bool {
    (raw_type & !0x1000) == 0x0900
}

fn column_width(raw_type: u32, bytes_per_strref: usize) -> usize {
    if is_binary_type(raw_type) {
        2
    } else if raw_type & 0x0800 != 0 {
        bytes_per_strref
    } else {
        let low = (raw_type & 0xff) as usize;
        if low <= 2 { 2 } else { 4 }
    }
}

fn push_unsigned(out: &mut Vec<u8>, value: u32, width: usize) {
    for index in 0..width {
        out.push(((value >> (index * 8)) & 0xff) as u8);
    }
}

fn encode_table<'a>(
    schema: &[(&str, u32)],
    rows: &[Vec<TestCell<'a>>],
    bytes_per_strref: usize,
    strings: &mut TestStrings,
) -> Vec<u8> {
    let mut out = Vec::new();
    for (column_index, (_, raw_type)) in schema.iter().enumerate() {
        let width = column_width(*raw_type, bytes_per_strref);
        for row in rows {
            let cell = row.get(column_index).cloned().unwrap_or(TestCell::NullInt);
            if is_binary_type(*raw_type) {
                let value = match cell {
                    TestCell::Binary(value) => value,
                    TestCell::Int(value) => value as u16,
                    _ => 0,
                };
                push_unsigned(&mut out, u32::from(value), 2);
            } else if *raw_type & 0x0800 != 0 {
                let id = match cell {
                    TestCell::Str(value) => strings.intern(value),
                    _ => 0,
                };
                push_unsigned(&mut out, id, width);
            } else {
                let raw = match cell {
                    TestCell::NullInt => 0u32,
                    TestCell::Int(value) => {
                        if width <= 2 {
                            (i64::from(value) + 0x8000) as u32 & 0xFFFF
                        } else {
                            (value as u32) ^ 0x8000_0000
                        }
                    }
                    _ => 0,
                };
                push_unsigned(&mut out, raw, width);
            }
        }
    }
    out
}

fn encode_test_stream_name(name: &str) -> String {
    let mut encoded = String::new();
    encoded.push('\u{4840}');
    for ch in name.chars() {
        let value = match ch {
            '0'..='9' => Some((ch as u32) - ('0' as u32)),
            'A'..='Z' => Some((ch as u32) - ('A' as u32) + 10),
            'a'..='z' => Some((ch as u32) - ('a' as u32) + 36),
            '.' => Some(62),
            '_' => Some(63),
            _ => None,
        };
        match value {
            Some(value) => {
                if let Some(encoded_char) = char::from_u32(0x4800 + value) {
                    encoded.push(encoded_char);
                }
            }
            None => encoded.push(ch),
        }
    }
    encoded
}

type TestSpec<'a> = (&'a str, Vec<(&'a str, u32)>, Vec<Vec<TestCell<'a>>>);

fn build_msi_fixture(specs: &[TestSpec<'_>], long_refs: bool, encode_names: bool) -> Vec<u8> {
    let mut strings = TestStrings::new();
    let bytes_per_strref = if long_refs { 3 } else { 2 };
    let tables_schema = vec![("Name", STRING_KEY)];
    let columns_schema = vec![
        ("Table", STRING_KEY),
        ("Number", INT2_KEY),
        ("Name", STRING_PLAIN),
        ("Type", INT2),
    ];

    let mut all_schemas: Vec<(&str, Vec<(&str, u32)>)> = vec![
        ("_Tables", tables_schema.clone()),
        ("_Columns", columns_schema.clone()),
    ];
    for (name, columns, _) in specs {
        all_schemas.push((*name, columns.clone()));
    }

    let mut table_rows: Vec<Vec<TestCell<'_>>> = Vec::new();
    let mut column_rows: Vec<Vec<TestCell<'_>>> = Vec::new();
    for (table_name, columns) in &all_schemas {
        table_rows.push(vec![TestCell::Str(table_name)]);
        for (index, (column_name, raw_type)) in columns.iter().enumerate() {
            column_rows.push(vec![
                TestCell::Str(table_name),
                TestCell::Int((index + 1) as i32),
                TestCell::Str(column_name),
                TestCell::Int(*raw_type as i32),
            ]);
        }
    }

    let tables_bytes = encode_table(&tables_schema, &table_rows, bytes_per_strref, &mut strings);
    let columns_bytes = encode_table(
        &columns_schema,
        &column_rows,
        bytes_per_strref,
        &mut strings,
    );
    let mut encoded_tables: Vec<(String, Vec<u8>)> = vec![
        ("_Tables".to_string(), tables_bytes),
        ("_Columns".to_string(), columns_bytes),
    ];
    for (name, columns, rows) in specs {
        let bytes = encode_table(columns, rows, bytes_per_strref, &mut strings);
        encoded_tables.push(((*name).to_string(), bytes));
    }
    let (pool, data) = strings.finish(long_refs);
    let mut streams: Vec<(String, Vec<u8>)> = vec![
        ("_StringPool".to_string(), pool),
        ("_StringData".to_string(), data),
    ];
    streams.extend(encoded_tables);
    let stream_refs: Vec<(String, Vec<u8>)> = streams
        .into_iter()
        .map(|(name, bytes)| {
            let stored_name = if encode_names {
                encode_test_stream_name(&name)
            } else {
                name
            };
            (stored_name, bytes)
        })
        .collect();
    let cfb_streams: Vec<(&str, &[u8])> = stream_refs
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    build_cfb(&cfb_streams)
}

fn sample_specs() -> Vec<TestSpec<'static>> {
    vec![
        (
            "Property",
            vec![("Property", STRING_KEY), ("Value", STRING_PLAIN)],
            vec![
                vec![
                    TestCell::Str("ProductName"),
                    TestCell::Str("DiffEverything"),
                ],
                vec![TestCell::Str("Manufacturer"), TestCell::Str("Café")],
                vec![TestCell::Str("Empty"), TestCell::Str("")],
            ],
        ),
        (
            "Feature",
            vec![
                ("Feature", STRING_KEY),
                ("Title", STRING_PLAIN),
                ("Level", INT2),
                ("Attributes", INT2_NULLABLE),
            ],
            vec![
                vec![
                    TestCell::Str("Main"),
                    TestCell::Str("Main Feature"),
                    TestCell::Int(1),
                    TestCell::Int(8),
                ],
                vec![
                    TestCell::Str("Optional"),
                    TestCell::Str("Optional Feature"),
                    TestCell::Int(-2),
                    TestCell::NullInt,
                ],
            ],
        ),
        (
            "BinaryFlags",
            vec![("Name", STRING_KEY), ("Flags", BINARY_FLAGS)],
            vec![
                vec![TestCell::Str("FlagOne"), TestCell::Binary(5)],
                vec![TestCell::Str("FlagTwo"), TestCell::Binary(0x12)],
            ],
        ),
    ]
}

#[test]
fn decodes_msi_stream_names() {
    for name in [
        "Property",
        "_StringPool",
        "_Columns",
        "InstallExecuteSequence",
    ] {
        let encoded = encode_test_stream_name(name);
        assert_eq!(decode_stream_name(&encoded), name);
        assert_eq!(decode_stream_name(name), name);
    }
    assert_eq!(decode_stream_name("\u{4840}"), "");
}

#[test]
fn parses_strings_schemas_rows_and_integer_bias() {
    let bytes = build_msi_fixture(&sample_specs(), false, false);
    let value = parse_msi(&bytes).expect("msi should parse");
    assert_eq!(value["format"], "msi");
    assert_eq!(value["codepage"], 1252);
    assert_eq!(value["bytes_per_strref"], 2);
    assert_eq!(value["truncated"], false);

    let property = &value["tables"]["Property"];
    assert_eq!(property["row_count"], 3);
    assert_eq!(property["rows_truncated"], false);
    let property_rows = property["rows"].as_array().expect("property rows");
    assert_eq!(property_rows[0]["Property"], "ProductName");
    assert_eq!(property_rows[0]["Value"], "DiffEverything");
    assert_eq!(property_rows[1]["Value"], "Café");
    assert_eq!(property_rows[2]["Value"], "");
    let columns = property["columns"].as_array().expect("columns");
    assert_eq!(columns[0]["name"], "Property");
    assert_eq!(columns[0]["type"], "string");
    assert_eq!(columns[0]["key"], true);
    assert!(
        columns[0]["flags"]
            .as_array()
            .is_some_and(|f| !f.is_empty())
    );

    let feature = &value["tables"]["Feature"];
    let feature_rows = feature["rows"].as_array().expect("feature rows");
    assert_eq!(feature_rows[0]["Level"], 1);
    assert_eq!(feature_rows[0]["Attributes"], 8);
    assert_eq!(feature_rows[1]["Level"], -2);
    assert_eq!(feature_rows[1]["Attributes"], Value::Null);

    let binary = &value["tables"]["BinaryFlags"];
    assert_eq!(binary["columns"][1]["type"], "binary");
    assert_eq!(binary["rows"][0]["Flags"], 5);
    assert_eq!(binary["rows"][1]["Flags"], 0x12);

    let tables = &value["tables"]["_Tables"];
    let declared = value["declared_tables"]
        .as_array()
        .expect("declared tables");
    assert!(declared.iter().any(|name| name == "Property"));
    assert_eq!(tables["row_count"], 5);
    assert_eq!(value["tables"]["_Columns"]["row_count"], 13);
}

#[test]
fn parses_long_string_refs_and_encoded_stream_names() {
    let bytes = build_msi_fixture(&sample_specs(), true, true);
    let value = parse_msi(&bytes).expect("encoded MSI should parse");
    assert_eq!(value["bytes_per_strref"], 3);
    assert_eq!(value["tables"]["Property"]["rows"][1]["Value"], "Café");
    assert_eq!(value["tables"]["Feature"]["rows"][1]["Level"], -2);
}

#[test]
fn caps_table_rows_with_truncation_marker() {
    let strings: Vec<String> = (0..1005).map(|index| format!("Row{index:04}")).collect();
    let rows: Vec<Vec<TestCell<'_>>> = strings
        .iter()
        .map(|name| vec![TestCell::Str(name.as_str())])
        .collect();
    let specs = vec![("Many", vec![("Name", STRING_KEY)], rows)];
    let bytes = build_msi_fixture(&specs, false, false);
    let value = parse_msi(&bytes).expect("msi with many rows should parse");
    let table = &value["tables"]["Many"];
    assert_eq!(table["row_count"], 1005);
    assert_eq!(table["rows"].as_array().map(Vec::len), Some(1000));
    assert_eq!(table["rows_truncated"], true);
    assert_eq!(value["truncated"], true);
    assert_eq!(table["rows"][999]["Name"], "Row0999");
}

#[test]
fn malformed_msi_inputs_return_errors() {
    assert!(parse_msi(b"not a CFB").is_err());
    let missing_pool = build_cfb(&[("Property", b"data")]);
    assert!(parse_msi(&missing_pool).is_err());

    let bad_pool = build_cfb(&[
        ("_StringPool", b"\x01\x02"),
        ("_StringData", b""),
        ("_Columns", b""),
    ]);
    assert!(parse_msi(&bad_pool).is_err());

    let missing_columns = build_cfb(&[
        ("_StringPool", &{
            let mut pool = Vec::new();
            pool.extend_from_slice(&1252u16.to_le_bytes());
            pool.extend_from_slice(&0u16.to_le_bytes());
            pool
        }),
        ("_StringData", b""),
    ]);
    assert!(parse_msi(&missing_columns).is_err());
}
