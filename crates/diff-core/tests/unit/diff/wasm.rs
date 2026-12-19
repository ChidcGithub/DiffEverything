//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

fn uleb(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn uleb64(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn encode_name(name: &str, out: &mut Vec<u8>) {
    uleb(name.len() as u32, out);
    out.extend_from_slice(name.as_bytes());
}

fn wasm_module(sections: Vec<(u8, Vec<u8>)>) -> Vec<u8> {
    let mut bytes = b"\0asm\x01\0\0\0".to_vec();
    for (id, payload) in sections {
        bytes.push(id);
        uleb(payload.len() as u32, &mut bytes);
        bytes.extend_from_slice(&payload);
    }
    bytes
}

fn custom_section(name: &str, contents: &[u8]) -> (u8, Vec<u8>) {
    let mut payload = Vec::new();
    encode_name(name, &mut payload);
    payload.extend_from_slice(contents);
    (0, payload)
}

fn type_section() -> Vec<u8> {
    vec![0x01, 0x60, 0x00, 0x00]
}

#[test]
fn parses_exports_functions_and_code() {
    let bytes = std::fs::read(fixture("wasm/old.wasm")).unwrap();
    let value = parse_wasm(&bytes).unwrap();
    assert_eq!(value["format"], "wasm");
    assert_eq!(value["version"], 1);
    assert!(
        value["exports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|export| export["name"] == "add")
    );
    assert!(!value["code"].as_array().unwrap().is_empty());
    assert_eq!(value["globals"][0]["type"], "i32");
    assert_eq!(value["globals"][0]["mutable"], true);
    assert!(value["globals"][0]["init"]["digest"].is_string());
}

#[test]
fn rejects_truncated_binary() {
    let bytes = std::fs::read(fixture("wasm/old.wasm")).unwrap();
    assert!(parse_wasm(&bytes[..12]).is_err());
}

#[test]
fn validates_leb128_boundaries() {
    assert_eq!(Reader::new(&[0x00]).uleb().unwrap(), 0);
    assert_eq!(Reader::new(&[0xe5, 0x8e, 0x26]).uleb().unwrap(), 624_485);
    assert_eq!(
        Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x00]).uleb().unwrap(),
        0
    );
    assert_eq!(
        Reader::new(&[0xff, 0xff, 0xff, 0xff, 0x0f]).uleb().unwrap(),
        u32::MAX
    );
    assert!(Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x10]).uleb().is_err());
    assert!(
        Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00])
            .uleb()
            .is_err()
    );
    assert!(Reader::new(&[0x80]).uleb().is_err());

    let mut max64 = vec![0xff; 9];
    max64.push(0x01);
    assert_eq!(Reader::new(&max64).uleb64().unwrap(), u64::MAX);
    let mut bad64 = vec![0xff; 9];
    bad64.push(0x02);
    assert!(Reader::new(&bad64).uleb64().is_err());

    assert!(Reader::new(&[0x7f]).sleb(32).is_ok());
    assert!(
        Reader::new(&[0xff, 0xff, 0xff, 0xff, 0x07])
            .sleb(32)
            .is_ok()
    );
    assert!(
        Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x78])
            .sleb(32)
            .is_ok()
    );
    assert!(
        Reader::new(&[0xff, 0xff, 0xff, 0xff, 0x0f])
            .sleb(32)
            .is_err()
    );
    assert!(
        Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00])
            .sleb(32)
            .is_err()
    );

    let mut truncated_section_size = b"\0asm\x01\0\0\0".to_vec();
    truncated_section_size.push(1);
    truncated_section_size.extend_from_slice(&[0x80, 0x80, 0x80, 0x80, 0x10]);
    assert!(parse_wasm(&truncated_section_size).is_err());
}

#[test]
fn parses_multiple_globals_and_detects_initializer_changes() {
    let mut globals = Vec::new();
    uleb(2, &mut globals);
    // i32 immutable initializer 11: the immediate byte is also 0x0b (end).
    globals.extend_from_slice(&[0x7f, 0x00, 0x41, 0x0b, 0x0b]);
    globals.extend_from_slice(&[0x7e, 0x01, 0x42, 0x07, 0x0b]);

    let module = wasm_module(vec![(6, globals.clone())]);
    let value = parse_wasm(&module).unwrap();
    let values = value["globals"].as_array().unwrap();
    assert_eq!(values.len(), 2);
    assert_eq!(values[0]["type"], "i32");
    assert_eq!(values[0]["mutable"], false);
    assert_eq!(values[1]["type"], "i64");
    assert_eq!(values[1]["mutable"], true);
    let first_digest = values[0]["init"]["digest"].as_str().unwrap().to_string();
    let second_digest = values[1]["init"]["digest"].as_str().unwrap().to_string();

    globals[9] = 0x08;
    let changed = parse_wasm(&wasm_module(vec![(6, globals)])).unwrap();
    assert_eq!(
        changed["globals"][0]["init"]["digest"].as_str().unwrap(),
        first_digest
    );
    assert_ne!(
        changed["globals"][1]["init"]["digest"].as_str().unwrap(),
        second_digest
    );

    let mut extended = Vec::new();
    uleb(1, &mut extended);
    extended.extend_from_slice(&[0x7f, 0x00, 0x41, 0x01, 0x41, 0x02, 0x6a, 0x0b]);
    let value = parse_wasm(&wasm_module(vec![(6, extended)])).unwrap();
    assert_eq!(value["globals"][0]["init"]["size"], 6);

    let mut invalid_opcode = Vec::new();
    uleb(1, &mut invalid_opcode);
    invalid_opcode.extend_from_slice(&[0x7f, 0x00, 0x20, 0x00, 0x0b]);
    assert!(parse_wasm(&wasm_module(vec![(6, invalid_opcode)])).is_err());

    let mut invalid_leb = Vec::new();
    uleb(1, &mut invalid_leb);
    invalid_leb.extend_from_slice(&[0x7f, 0x00, 0x41, 0x80, 0x80, 0x80, 0x80, 0x10, 0x0b]);
    assert!(parse_wasm(&wasm_module(vec![(6, invalid_leb)])).is_err());
}

#[test]
fn reports_table_element_types_and_memory_flags() {
    let mut tables = Vec::new();
    uleb(1, &mut tables);
    tables.extend_from_slice(&[0x70, 0x01, 0x01, 0x02]);

    let mut memory = Vec::new();
    uleb(1, &mut memory);
    memory.extend_from_slice(&[0x03, 0x01, 0x01]);

    let value = parse_wasm(&wasm_module(vec![(4, tables), (5, memory)])).unwrap();
    assert_eq!(value["tables"][0]["element"], "funcref");
    assert_eq!(value["tables"][0]["min"], 1);
    assert_eq!(value["tables"][0]["max"], 2);
    assert_eq!(value["memories"][0]["min"], 1);
    assert_eq!(value["memories"][0]["max"], 1);
    assert_eq!(value["memories"][0]["shared"], true);

    let mut memory64 = Vec::new();
    uleb(1, &mut memory64);
    memory64.extend_from_slice(&[0x05]);
    uleb64(0x1_0000_0000, &mut memory64);
    uleb64(0x1_0000_0000, &mut memory64);
    let value = parse_wasm(&wasm_module(vec![(5, memory64)])).unwrap();
    assert_eq!(value["memories"][0]["min"], 0x1_0000_0000u64);
    assert_eq!(value["memories"][0]["memory64"], true);

    let mut import = Vec::new();
    uleb(1, &mut import);
    encode_name("env", &mut import);
    encode_name("t", &mut import);
    import.push(1);
    import.extend_from_slice(&[0x70, 0x00, 0x01]);
    let value = parse_wasm(&wasm_module(vec![(2, import)])).unwrap();
    assert_eq!(value["imports"][0]["kind"], "table");
    assert_eq!(value["imports"][0]["element"], "funcref");
    assert_eq!(value["imports"][0]["limits"]["min"], 1);

    let mut bad_element = Vec::new();
    uleb(1, &mut bad_element);
    bad_element.extend_from_slice(&[0x7f, 0x00, 0x01]);
    assert!(parse_wasm(&wasm_module(vec![(4, bad_element)])).is_err());

    let mut bad_table_flags = Vec::new();
    uleb(1, &mut bad_table_flags);
    bad_table_flags.extend_from_slice(&[0x70, 0x02, 0x01]);
    assert!(parse_wasm(&wasm_module(vec![(4, bad_table_flags)])).is_err());

    let mut bad_max = Vec::new();
    uleb(1, &mut bad_max);
    bad_max.extend_from_slice(&[0x01, 0x02, 0x01]);
    assert!(parse_wasm(&wasm_module(vec![(5, bad_max)])).is_err());

    let mut shared_without_max = Vec::new();
    uleb(1, &mut shared_without_max);
    shared_without_max.extend_from_slice(&[0x02, 0x01]);
    assert!(parse_wasm(&wasm_module(vec![(5, shared_without_max)])).is_err());

    let mut too_large = Vec::new();
    uleb(1, &mut too_large);
    too_large.push(0x00);
    uleb(65_537, &mut too_large);
    assert!(parse_wasm(&wasm_module(vec![(5, too_large)])).is_err());
}

#[test]
fn parses_data_elements_and_validates_data_count() {
    let function = vec![0x01, 0x00];
    let table = vec![0x01, 0x70, 0x00, 0x01];
    let element = vec![
        0x01, // one segment
        0x00, // active, table 0
        0x41, 0x00, 0x0b, // offset i32.const 0
        0x01, 0x00, // funcidx vector [0]
    ];
    let data_count = vec![0x01];
    let code = vec![0x01, 0x02, 0x00, 0x0b];
    let data = vec![0x01, 0x01, 0x03, b'a', b'b', b'c'];

    let sections = |data_count: Vec<u8>, data: Vec<u8>| {
        wasm_module(vec![
            (1, type_section()),
            (3, function.clone()),
            (4, table.clone()),
            (9, element.clone()),
            (12, data_count),
            (10, code.clone()),
            (11, data),
        ])
    };

    let value = parse_wasm(&sections(data_count.clone(), data.clone())).unwrap();
    assert_eq!(value["types"][0]["params"].as_array().unwrap().len(), 0);
    assert_eq!(value["tables"][0]["element"], "funcref");
    assert_eq!(value["elements"]["count"], 1);
    assert_eq!(value["elements"]["segments"][0]["mode"], "active");
    assert_eq!(value["elements"]["segments"][0]["table"], 0);
    assert_eq!(value["elements"]["segments"][0]["element"], "funcref");
    assert_eq!(value["elements"]["segments"][0]["items"][0], 0);
    assert!(value["elements"]["segments"][0]["offset"]["digest"].is_string());
    assert_eq!(value["data_count"], 1);
    assert_eq!(value["data"]["count"], 1);
    assert_eq!(value["data"]["segments"][0]["mode"], "passive");
    assert_eq!(value["data"]["segments"][0]["size"], 3);
    let original_digest = value["data"]["segments"][0]["digest"]
        .as_str()
        .unwrap()
        .to_string();

    let changed_data = vec![0x01, 0x01, 0x03, b'a', b'b', b'd'];
    let changed = parse_wasm(&sections(data_count, changed_data)).unwrap();
    assert_ne!(
        changed["data"]["segments"][0]["digest"].as_str().unwrap(),
        original_digest
    );
    let diff = crate::diff::structured::compare_values("wasm", &value, &changed, 50);
    assert!(diff.changes.iter().any(|change| {
        change.path == "$.data.segments[0].digest" || change.path == "$.data.digest"
    }));

    assert!(parse_wasm(&sections(vec![0x02], data.clone())).is_err());

    let mut memory = Vec::new();
    uleb(1, &mut memory);
    memory.extend_from_slice(&[0x00, 0x01]);
    let mut active_data = Vec::new();
    uleb(2, &mut active_data);
    active_data.extend_from_slice(&[0x00, 0x41, 0x00, 0x0b, 0x01, 0x09]);
    active_data.extend_from_slice(&[0x02, 0x00, 0x41, 0x04, 0x0b, 0x00]);
    let value = parse_wasm(&wasm_module(vec![(5, memory), (11, active_data)])).unwrap();
    let segments = value["data"]["segments"].as_array().unwrap();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0]["mode"], "active");
    assert_eq!(segments[0]["memory"], 0);
    assert_eq!(segments[0]["size"], 1);
    assert_eq!(segments[1]["mode"], "active");
    assert_eq!(segments[1]["memory"], 0);
    assert_eq!(segments[1]["size"], 0);

    let passive_expr_elements = vec![
        0x01, // one segment
        0x05, // passive with reference type and expressions
        0x6f, // externref
        0x01, // one expression
        0xd0, 0x6f, 0x0b, // ref.null extern
    ];
    let value = parse_wasm(&wasm_module(vec![(9, passive_expr_elements)])).unwrap();
    assert_eq!(value["elements"]["segments"][0]["mode"], "passive");
    assert_eq!(value["elements"]["segments"][0]["element"], "externref");
    assert_eq!(value["elements"]["segments"][0]["items"][0]["size"], 3);
}

#[test]
fn rejects_invalid_sections_and_indices() {
    assert!(parse_wasm(&wasm_module(vec![(42, vec![])])).is_err());

    assert!(
        parse_wasm(&wasm_module(vec![
            (3, vec![0x01, 0x00]),
            (1, type_section()),
        ]))
        .is_err()
    );

    assert!(
        parse_wasm(&wasm_module(
            vec![(1, type_section()), (1, type_section()),]
        ))
        .is_err()
    );

    let mut trailing_type = type_section();
    trailing_type.push(0xff);
    assert!(parse_wasm(&wasm_module(vec![(1, trailing_type)])).is_err());

    assert!(parse_wasm(&wasm_module(vec![(8, vec![0x00, 0xff])])).is_err());

    assert!(parse_wasm(&wasm_module(vec![custom_section("x", &[])])).is_ok());
    let invalid_name = (0, vec![0x01, 0xff]);
    assert!(parse_wasm(&wasm_module(vec![invalid_name])).is_err());

    let bad_valtype = vec![0x01, 0x60, 0x01, 0x40, 0x00];
    assert!(parse_wasm(&wasm_module(vec![(1, bad_valtype)])).is_err());

    assert!(parse_wasm(&wasm_module(vec![(3, vec![0x01, 0x00])])).is_err());
    assert!(parse_wasm(&wasm_module(vec![(10, vec![0x01, 0x02, 0x00, 0x0b])])).is_err());

    let mut bad_import_kind = Vec::new();
    uleb(1, &mut bad_import_kind);
    encode_name("m", &mut bad_import_kind);
    encode_name("n", &mut bad_import_kind);
    bad_import_kind.push(5);
    assert!(parse_wasm(&wasm_module(vec![(2, bad_import_kind)])).is_err());

    let mut bad_mutability = Vec::new();
    uleb(1, &mut bad_mutability);
    bad_mutability.extend_from_slice(&[0x7f, 0x02, 0x41, 0x00, 0x0b]);
    assert!(parse_wasm(&wasm_module(vec![(6, bad_mutability)])).is_err());

    let mut duplicate_exports = Vec::new();
    uleb(2, &mut duplicate_exports);
    for _ in 0..2 {
        encode_name("a", &mut duplicate_exports);
        duplicate_exports.extend_from_slice(&[0x03, 0x00]);
    }
    assert!(parse_wasm(&wasm_module(vec![(7, duplicate_exports)])).is_err());

    let mut out_of_bounds_export = Vec::new();
    uleb(1, &mut out_of_bounds_export);
    encode_name("f", &mut out_of_bounds_export);
    out_of_bounds_export.extend_from_slice(&[0x00, 0x00]);
    assert!(parse_wasm(&wasm_module(vec![(7, out_of_bounds_export)])).is_err());

    assert!(parse_wasm(&wasm_module(vec![(8, vec![0x00])])).is_err());

    let mut missing_type = wasm_module(vec![
        (1, vec![0x00]),
        (3, vec![0x01, 0x05]),
        (10, vec![0x01, 0x02, 0x00, 0x0b]),
    ]);
    assert!(parse_wasm(&missing_type).is_err());
    missing_type.truncate(8);
    assert!(parse_wasm(&missing_type).is_ok());
}

#[test]
fn sorts_exports_and_custom_sections_deterministically() {
    let mut globals = Vec::new();
    uleb(2, &mut globals);
    for _ in 0..2 {
        globals.extend_from_slice(&[0x7f, 0x00, 0x41, 0x00, 0x0b]);
    }

    let mut exports_ab = Vec::new();
    uleb(2, &mut exports_ab);
    encode_name("a", &mut exports_ab);
    exports_ab.extend_from_slice(&[0x03, 0x00]);
    encode_name("b", &mut exports_ab);
    exports_ab.extend_from_slice(&[0x03, 0x01]);

    let mut exports_ba = Vec::new();
    uleb(2, &mut exports_ba);
    encode_name("b", &mut exports_ba);
    exports_ba.extend_from_slice(&[0x03, 0x01]);
    encode_name("a", &mut exports_ba);
    exports_ba.extend_from_slice(&[0x03, 0x00]);

    let left = parse_wasm(&wasm_module(vec![(6, globals.clone()), (7, exports_ab)])).unwrap();
    let right = parse_wasm(&wasm_module(vec![(6, globals), (7, exports_ba)])).unwrap();
    assert_eq!(left, right);
    assert_eq!(left["exports"][0]["name"], "a");
    assert_eq!(left["exports"][1]["name"], "b");

    let left = parse_wasm(&wasm_module(vec![
        custom_section("x", &[1]),
        custom_section("x", &[2]),
    ]))
    .unwrap();
    let right = parse_wasm(&wasm_module(vec![
        custom_section("x", &[2]),
        custom_section("x", &[1]),
    ]))
    .unwrap();
    assert_eq!(left, right);
    assert_ne!(
        left["custom_sections"][0]["digest"],
        left["custom_sections"][1]["digest"]
    );
}
