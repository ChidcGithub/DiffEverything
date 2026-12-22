//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

fn short_ascii(out: &mut Vec<u8>, text: &str) {
    out.push(b'z');
    out.push(u8::try_from(text.len()).unwrap());
    out.extend_from_slice(text.as_bytes());
}

fn bytes_object(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b's');
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
    out.extend_from_slice(bytes);
}

fn small_tuple(out: &mut Vec<u8>, items: &[Vec<u8>]) {
    assert!(items.len() < 256);
    out.push(b')');
    out.push(u8::try_from(items.len()).unwrap());
    for item in items {
        out.extend_from_slice(item);
    }
}

fn string_item_short(text: &str) -> Vec<u8> {
    let mut item = Vec::new();
    short_ascii(&mut item, text);
    item
}

fn int_item(value: i32) -> Vec<u8> {
    let mut item = Vec::new();
    item.push(b'i');
    item.extend_from_slice(&value.to_le_bytes());
    item
}

fn nested_code_311(name: &str, qualname: &str, filename: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(b'c');
    for value in [0i32, 0, 0, 1, 3] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    bytes_object(&mut out, &[0x97, 0x00, 0x64, 0x01, 0x53, 0x00]);
    let consts = vec![b'N'];
    small_tuple(&mut out, &[consts]);
    small_tuple(&mut out, &[string_item_short("inner")]);
    let mut locals = Vec::new();
    short_ascii(&mut locals, "x");
    small_tuple(&mut out, &[locals]);
    bytes_object(&mut out, &[0x20]);
    short_ascii(&mut out, filename);
    short_ascii(&mut out, name);
    short_ascii(&mut out, qualname);
    out.extend_from_slice(&2i32.to_le_bytes());
    bytes_object(&mut out, &[0x80, 0x01]);
    bytes_object(&mut out, &[]);
    out
}

fn code_311_payload(bytecode: &[u8], value: i32, include_nested: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(b'c');
    for field in [1i32, 1, 0, 2, 3] {
        out.extend_from_slice(&field.to_le_bytes());
    }
    bytes_object(&mut out, bytecode);
    let mut constants = vec![vec![b'N'], vec![b'T'], int_item(value)];
    let mut bytes_const = Vec::new();
    bytes_object(&mut bytes_const, b"hello");
    constants.push(bytes_const);
    if include_nested {
        constants.push(nested_code_311("inner", "outer.<locals>.inner", "demo.py"));
    }
    small_tuple(&mut out, &constants);
    let names = vec![string_item_short("print"), string_item_short("len")];
    small_tuple(&mut out, &names);
    let localsplus = vec![
        string_item_short("x"),
        string_item_short("y"),
        string_item_short("cell"),
        string_item_short("free"),
    ];
    small_tuple(&mut out, &localsplus);
    bytes_object(&mut out, &[0x20, 0x20, 0x60, 0x80]);
    short_ascii(&mut out, "demo.py");
    short_ascii(&mut out, "outer");
    short_ascii(&mut out, "outer");
    out.extend_from_slice(&1i32.to_le_bytes());
    bytes_object(&mut out, &[0x80, 0x00, 0x80, 0x01]);
    bytes_object(&mut out, &[0x01, 0x02]);
    out
}

fn pyc_311(bytecode: &[u8], value: i32, hash_based: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&3495u16.to_le_bytes());
    out.extend_from_slice(b"\r\n");
    if hash_based {
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
    } else {
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        out.extend_from_slice(&321u32.to_le_bytes());
    }
    out.extend_from_slice(&code_311_payload(bytecode, value, true));
    out
}

fn code_27_payload() -> Vec<u8> {
    let mut out = Vec::new();
    out.push(b'c');
    for field in [1i32, 1, 2, 3] {
        out.extend_from_slice(&field.to_le_bytes());
    }
    bytes_object(&mut out, &[0x64, 0x00, 0x00, 0x53]);
    let constants = vec![int_item(7)];
    small_tuple(&mut out, &constants);
    small_tuple(&mut out, &[string_item_short("print")]);
    small_tuple(&mut out, &[string_item_short("value")]);
    small_tuple(&mut out, &[]);
    small_tuple(&mut out, &[]);
    bytes_object(&mut out, b"legacy.py");
    bytes_object(&mut out, b"legacy_fn");
    out.extend_from_slice(&10i32.to_le_bytes());
    bytes_object(&mut out, &[]);
    out
}

fn pyc_27() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&62211u16.to_le_bytes());
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&0x0102_0304u32.to_le_bytes());
    out.extend_from_slice(&code_27_payload());
    out
}

#[test]
fn parses_python_311_code_metadata() {
    let value = parse_pyc(&pyc_311(&[0x97, 0x00, 0x64, 0x01], 42, false)).unwrap();
    assert_eq!(value["format"], "pyc");
    assert_eq!(value["magic"], 3495);
    assert_eq!(value["magic_hex"], "0x0da7");
    assert_eq!(value["python_version"], "3.11");
    assert_eq!(value["header"]["kind"], "timestamp");
    assert_eq!(value["header"]["flags"], 0);
    assert_eq!(value["header"]["hash_based"], false);
    assert_eq!(value["header"]["timestamp"], 0x1234_5678u32);
    assert_eq!(value["header"]["source_size"], 321);
    let code = &value["code"];
    assert_eq!(code["filename"], "demo.py");
    assert_eq!(code["name"], "outer");
    assert_eq!(code["qualname"], "outer");
    assert_eq!(code["firstlineno"], 1);
    assert_eq!(code["argcount"], 1);
    assert_eq!(code["posonlyargcount"], 1);
    assert_eq!(code["kwonlyargcount"], 0);
    assert_eq!(code["nlocals"], 3);
    assert_eq!(code["stacksize"], 2);
    assert_eq!(code["flags"], 3);
    assert_eq!(code["code"]["size"], 4);
    assert_eq!(code["constants"]["count"], 5);
    assert_eq!(code["constants"]["items"][0], Value::Null);
    assert_eq!(code["constants"]["items"][1], Value::Bool(true));
    assert_eq!(code["constants"]["items"][2], 42);
    assert_eq!(code["constants"]["items"][3]["type"], "bytes");
    assert_eq!(code["constants"]["items"][3]["size"], 5);
    assert_eq!(code["constants"]["items"][4]["type"], "code");
    assert_eq!(code["constants"]["items"][4]["name"], "inner");
    assert_eq!(code["names"], json!(["print", "len"]));
    assert_eq!(code["varnames"], json!(["x", "y", "cell"]));
    assert_eq!(code["cellvars"], json!(["cell"]));
    assert_eq!(code["freevars"], json!(["free"]));
    assert_eq!(code["line_table"]["kind"], "linetable");
    assert_eq!(code["line_table"]["present"], true);
    assert_eq!(code["line_table"]["size"], 4);
    assert_eq!(code["exception_table"]["present"], true);
    assert_eq!(code["exception_table"]["size"], 2);
    assert_eq!(code["nested_code_objects"].as_array().unwrap().len(), 1);
    assert_eq!(code["nested_code_objects"][0]["name"], "inner");
    assert_eq!(
        code["nested_code_objects"][0]["qualname"],
        "outer.<locals>.inner"
    );
    assert_eq!(code["nested_code_objects"][0]["firstlineno"], 2);
}

#[test]
fn parses_hash_based_pep552_header() {
    let value = parse_pyc(&pyc_311(&[0x97, 0x00], 1, true)).unwrap();
    assert_eq!(value["header"]["kind"], "hash");
    assert_eq!(value["header"]["hash_based"], true);
    assert_eq!(value["header"]["check_source"], false);
    assert_eq!(value["header"]["source_hash"], "1122334455667788");
    assert_eq!(value["header"]["size"], 16);
}

#[test]
fn parses_python_27_code_metadata() {
    let value = parse_pyc(&pyc_27()).unwrap();
    assert_eq!(value["python_version"], "2.7");
    assert_eq!(value["header"]["size"], 8);
    assert_eq!(value["header"]["timestamp"], 0x0102_0304u32);
    let code = &value["code"];
    assert_eq!(code["filename"], "legacy.py");
    assert_eq!(code["name"], "legacy_fn");
    assert_eq!(code["qualname"], Value::Null);
    assert_eq!(code["argcount"], 1);
    assert_eq!(code["nlocals"], 1);
    assert_eq!(code["names"], json!(["print"]));
    assert_eq!(code["varnames"], json!(["value"]));
    assert_eq!(code["line_table"]["kind"], "lnotab");
    assert_eq!(code["line_table"]["present"], false);
    assert_eq!(code["exception_table"], Value::Null);
    assert_eq!(code["constants"]["items"][0], 7);
}

#[test]
fn handles_references_and_constants_digest() {
    let mut out = Vec::new();
    out.push(b'c');
    for field in [0i32, 0, 0, 1, 0] {
        out.extend_from_slice(&field.to_le_bytes());
    }
    bytes_object(&mut out, &[]);
    // First item: interned ASCII string with FLAG_REF registers ref 0.
    let mut first = vec![0x80 | b'Z', 3];
    first.extend_from_slice(b"abc");
    // Second item: TYPE_REF index 0 resolves to the same string.
    let mut second = vec![b'r'];
    second.extend_from_slice(&0i32.to_le_bytes());
    small_tuple(&mut out, &[first, second]);
    small_tuple(&mut out, &[]);
    small_tuple(&mut out, &[]);
    bytes_object(&mut out, &[]);
    short_ascii(&mut out, "ref.py");
    short_ascii(&mut out, "ref_mod");
    short_ascii(&mut out, "ref_mod");
    out.extend_from_slice(&1i32.to_le_bytes());
    bytes_object(&mut out, &[]);
    bytes_object(&mut out, &[]);
    let mut file = Vec::new();
    file.extend_from_slice(&3495u16.to_le_bytes());
    file.extend_from_slice(b"\r\n");
    file.extend_from_slice(&[0u8; 12]);
    file.extend_from_slice(&out);
    let left = parse_pyc(&file).unwrap();
    assert_eq!(left["code"]["constants"]["items"][0], "abc");
    assert_eq!(left["code"]["constants"]["items"][1], "abc");

    let mut changed = file.clone();
    let position = changed
        .windows(3)
        .position(|window| window == b"abc")
        .unwrap();
    changed[position] = b'x';
    let right = parse_pyc(&changed).unwrap();
    assert_ne!(
        left["code"]["constants"]["digest"],
        right["code"]["constants"]["digest"]
    );
}

#[test]
fn rejects_malformed_and_unsupported_pyc_files() {
    assert!(parse_pyc(b"").is_err());
    assert!(parse_pyc(b"\x03\xf3\r\n").is_err());
    let mut invalid_marker = pyc_311(&[0x64], 1, false);
    invalid_marker[2] = b'X';
    assert!(parse_pyc(&invalid_marker).is_err());

    let mut unsupported = pyc_311(&[0x64], 1, false);
    unsupported[..2].copy_from_slice(&123u16.to_le_bytes());
    assert!(parse_pyc(&unsupported).is_err());

    let mut bad_flags = pyc_311(&[0x64], 1, false);
    bad_flags[4..8].copy_from_slice(&0x80u32.to_le_bytes());
    assert!(parse_pyc(&bad_flags).is_err());

    let valid = pyc_311(&[0x64], 1, false);
    assert!(parse_pyc(&valid[..valid.len() - 1]).is_err());
    let mut trailing = valid.clone();
    trailing.push(0);
    assert!(parse_pyc(&trailing).is_err());

    // A container count larger than the remaining payload is rejected without
    // attempting a large allocation.
    let mut huge = Vec::new();
    huge.extend_from_slice(&3495u16.to_le_bytes());
    huge.extend_from_slice(b"\r\n");
    huge.extend_from_slice(&[0u8; 12]);
    huge.push(b'c');
    huge.extend_from_slice(&[0u8; 20]);
    huge.push(b'(');
    huge.extend_from_slice(&0x7fff_ffffi32.to_le_bytes());
    assert!(parse_pyc(&huge).is_err());

    assert!(!looks_like_pyc(b"not a pyc"));
    assert!(looks_like_pyc(&[0x03, 0xf3, 0x0d, 0x0a]));
    assert!(looks_like_pyc(&[0x2b, 0x0e, 0x0d, 0x0a]));
    assert!(looks_like_pyc(&[0xa7, 0x0d, 0x0d, 0x0a]));
}

#[test]
fn serialization_is_deterministic() {
    let first = serde_json::to_string(&parse_pyc(&pyc_311(&[0x64], 9, false)).unwrap()).unwrap();
    let second = serde_json::to_string(&parse_pyc(&pyc_311(&[0x64], 9, false)).unwrap()).unwrap();
    assert_eq!(first, second);
}
