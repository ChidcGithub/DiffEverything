//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

fn bson_string(value: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + value.len());
    out.extend_from_slice(&((value.len() + 1) as i32).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    out.push(0);
    out
}

fn cstring(value: &str) -> Vec<u8> {
    let mut out = value.as_bytes().to_vec();
    out.push(0);
    out
}

fn element(tag: u8, key: &str, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(3 + key.len() + value.len());
    out.push(tag);
    out.extend_from_slice(key.as_bytes());
    out.push(0);
    out.extend_from_slice(value);
    out
}

fn document(elements: &[Vec<u8>]) -> Vec<u8> {
    let body_len: usize = elements.iter().map(Vec::len).sum();
    let total = 4 + body_len + 1;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as i32).to_le_bytes());
    for element in elements {
        out.extend_from_slice(element);
    }
    out.push(0);
    out
}

#[test]
fn parses_nested_documents_arrays_and_scalars() {
    let nested = document(&[
        element(0x10, "x", &7i32.to_le_bytes()),
        element(0x02, "label", &bson_string("inner")),
    ]);
    let array = document(&[
        element(0x02, "0", &bson_string("a")),
        element(0x08, "1", &[1]),
        element(0x0A, "2", &[]),
    ]);
    let root = document(&[
        element(0x02, "name", &bson_string("hello")),
        element(0x03, "nested", &nested),
        element(0x04, "items", &array),
        element(0x01, "pi", &3.5f64.to_le_bytes()),
        element(0x08, "ok", &[1]),
        element(0x08, "no", &[0]),
        element(0x0A, "nothing", &[]),
        element(0x10, "i32", &(-42i32).to_le_bytes()),
        element(0x12, "i64", &9_000_000_000i64.to_le_bytes()),
    ]);

    let value = parse_bson(&root).unwrap();
    assert_eq!(value["name"], "hello");
    assert_eq!(value["nested"], json!({"x": 7, "label": "inner"}));
    assert_eq!(value["items"], json!(["a", true, null]));
    assert_eq!(value["pi"].as_f64(), Some(3.5));
    assert_eq!(value["ok"], true);
    assert_eq!(value["no"], false);
    assert_eq!(value["nothing"], Value::Null);
    assert_eq!(value["i32"], -42);
    assert_eq!(value["i64"], 9_000_000_000i64);
}

#[test]
fn parses_binary_objectid_date_regex_and_code_with_scope() {
    let binary = [0u8, 1, 2, 254];
    let mut binary_payload = Vec::new();
    binary_payload.extend_from_slice(&(binary.len() as i32).to_le_bytes());
    binary_payload.push(4);
    binary_payload.extend_from_slice(&binary);

    let object_id: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

    let mut regex_payload = cstring("^a.*b$");
    regex_payload.extend_from_slice(&cstring("im"));

    let scope = document(&[element(0x12, "limit", &10i64.to_le_bytes())]);
    let code = "return x < limit;";
    let code_string = bson_string(code);
    let total = 4 + code_string.len() + scope.len();
    let mut code_with_scope_payload = Vec::new();
    code_with_scope_payload.extend_from_slice(&(total as i32).to_le_bytes());
    code_with_scope_payload.extend_from_slice(&code_string);
    code_with_scope_payload.extend_from_slice(&scope);

    let doc = document(&[
        element(0x05, "data", &binary_payload),
        element(0x07, "oid", &object_id),
        element(0x09, "when", &(-1_700_000_000_000i64).to_le_bytes()),
        element(0x0B, "pattern", &regex_payload),
        element(0x0F, "fn", &code_with_scope_payload),
    ]);

    let value = parse_bson(&doc).unwrap();
    assert_eq!(value["data"], json!({"$binary": "AAEC/g==", "subtype": 4}));
    assert_eq!(value["oid"], "000102030405060708090a0b");
    assert_eq!(value["when"], json!({"$date_ms": -1_700_000_000_000i64}));
    assert_eq!(
        value["pattern"],
        json!({"$regex": "^a.*b$", "options": "im"})
    );
    assert_eq!(
        value["fn"],
        json!({
            "$code_with_scope": {
                "code": code,
                "scope": {"limit": 10},
            }
        })
    );
}

#[test]
fn parses_remaining_bson_types_and_non_finite_doubles() {
    let mut db_pointer_payload = bson_string("db.collection");
    db_pointer_payload.extend_from_slice(&[0xaa; 12]);

    let timestamp: u64 = (5u64 << 32) | 10;
    let decimal: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

    let doc = document(&[
        element(0x06, "undefined", &[]),
        element(0x0C, "pointer", &db_pointer_payload),
        element(0x0D, "js", &bson_string("function () {}")),
        element(0x0E, "sym", &bson_string("symbol")),
        element(0x11, "ts", &timestamp.to_le_bytes()),
        element(0x13, "decimal", &decimal),
        element(0x7F, "max", &[]),
        element(0xFF, "min", &[]),
        element(0x01, "nan", &f64::NAN.to_le_bytes()),
        element(0x01, "inf", &f64::INFINITY.to_le_bytes()),
        element(0x01, "neg_inf", &f64::NEG_INFINITY.to_le_bytes()),
    ]);

    let value = parse_bson(&doc).unwrap();
    assert_eq!(value["undefined"], json!({"$undefined": true}));
    assert_eq!(
        value["pointer"],
        json!({
            "$db_pointer": {
                "ref": "db.collection",
                "id": "aaaaaaaaaaaaaaaaaaaaaaaa",
            }
        })
    );
    assert_eq!(value["js"], "function () {}");
    assert_eq!(value["sym"], "symbol");
    assert_eq!(value["ts"], json!({"$timestamp": timestamp}));
    assert_eq!(
        value["decimal"],
        json!({"$decimal128": "000102030405060708090a0b0c0d0e0f"})
    );
    assert_eq!(value["max"], json!({"$max_key": true}));
    assert_eq!(value["min"], json!({"$min_key": true}));
    assert_eq!(value["nan"], json!({"$float": "nan"}));
    assert_eq!(value["inf"], json!({"$float": "inf"}));
    assert_eq!(value["neg_inf"], json!({"$float": "-inf"}));
}

#[test]
fn single_document_is_returned_directly_and_sequences_are_wrapped() {
    let first = document(&[element(0x10, "a", &1i32.to_le_bytes())]);
    let second = document(&[element(0x10, "b", &2i32.to_le_bytes())]);

    let single = parse_bson(&first).unwrap();
    assert_eq!(single, json!({"a": 1}));
    assert!(single.get("$documents").is_none());

    let mut combined = first;
    combined.extend_from_slice(&second);
    assert_eq!(
        parse_bson(&combined).unwrap(),
        json!({"$documents": [{"a": 1}, {"b": 2}]})
    );
}

#[test]
fn duplicate_document_keys_keep_the_last_value() {
    let doc = document(&[
        element(0x10, "a", &1i32.to_le_bytes()),
        element(0x10, "a", &2i32.to_le_bytes()),
    ]);
    assert_eq!(parse_bson(&doc).unwrap(), json!({"a": 2}));
}

#[test]
fn rejects_empty_truncated_and_bad_lengths() {
    assert!(parse_bson(&[]).is_err());
    assert!(parse_bson(&[4, 0, 0, 0]).is_err());
    assert!(parse_bson(&[5, 0, 0, 0]).is_err());
    assert_eq!(parse_bson(&[5, 0, 0, 0, 0]).unwrap(), json!({}));

    let valid = document(&[element(0x10, "a", &1i32.to_le_bytes())]);

    let mut truncated = valid.clone();
    truncated.pop();
    assert!(parse_bson(&truncated).is_err());

    let mut negative_length = valid.clone();
    negative_length[..4].copy_from_slice(&(-1i32).to_le_bytes());
    assert!(parse_bson(&negative_length).is_err());

    let mut too_small = valid.clone();
    too_small[..4].copy_from_slice(&4i32.to_le_bytes());
    assert!(parse_bson(&too_small).is_err());

    let mut too_large = valid.clone();
    too_large[..4].copy_from_slice(&(valid.len() as i32 + 1).to_le_bytes());
    assert!(parse_bson(&too_large).is_err());

    let mut trailing = valid.clone();
    trailing.extend_from_slice(&[1, 2, 3]);
    assert!(parse_bson(&trailing).is_err());

    let mut missing_terminator = valid;
    *missing_terminator.last_mut().unwrap() = 1;
    assert!(parse_bson(&missing_terminator).is_err());

    assert!(parse_bson(&[6, 0, 0, 0, 0, 0]).is_err());
}

#[test]
fn rejects_malformed_values_unknown_types_and_bad_arrays() {
    let unknown = document(&[element(0x42, "a", &[])]);
    assert!(parse_bson(&unknown).is_err());

    let bad_bool = document(&[element(0x08, "flag", &[2])]);
    assert!(parse_bson(&bad_bool).is_err());

    let mut unterminated_string = Vec::new();
    unterminated_string.extend_from_slice(&2i32.to_le_bytes());
    unterminated_string.extend_from_slice(b"hi");
    let bad_string = document(&[element(0x02, "s", &unterminated_string)]);
    assert!(parse_bson(&bad_string).is_err());

    let zero_length_string = document(&[element(0x02, "s", &0i32.to_le_bytes())]);
    assert!(parse_bson(&zero_length_string).is_err());

    let negative_length_string = document(&[element(0x02, "s", &(-1i32).to_le_bytes())]);
    assert!(parse_bson(&negative_length_string).is_err());

    let invalid_utf8 = document(&[element(0x02, "s", &[2, 0, 0, 0, 0xff, 0])]);
    assert!(parse_bson(&invalid_utf8).is_err());

    let negative_binary = document(&[element(0x05, "b", &(-1i32).to_le_bytes())]);
    assert!(parse_bson(&negative_binary).is_err());

    let short_binary = 1i32.to_le_bytes().to_vec();
    let truncated_binary = document(&[element(0x05, "b", &short_binary)]);
    assert!(parse_bson(&truncated_binary).is_err());

    let unterminated_key = [7u8, 0, 0, 0, 0x10, b'a', 0];
    assert!(parse_bson(&unterminated_key).is_err());

    let non_numeric_array = document(&[element(0x10, "x", &1i32.to_le_bytes())]);
    assert!(parse_bson(&document(&[element(0x04, "a", &non_numeric_array)])).is_err());

    let out_of_order_array = document(&[
        element(0x10, "0", &1i32.to_le_bytes()),
        element(0x10, "2", &3i32.to_le_bytes()),
    ]);
    assert!(parse_bson(&document(&[element(0x04, "a", &out_of_order_array)])).is_err());

    let leading_zero_array = document(&[element(0x10, "00", &1i32.to_le_bytes())]);
    assert!(parse_bson(&document(&[element(0x04, "a", &leading_zero_array)])).is_err());

    let scope = document(&[]);
    let code_string = bson_string("x");
    let mut body = code_string;
    body.extend_from_slice(&scope);
    let mut bad_total = Vec::new();
    bad_total.extend_from_slice(&((4 + body.len() + 1) as i32).to_le_bytes());
    bad_total.extend_from_slice(&body);
    assert!(parse_bson(&document(&[element(0x0F, "c", &bad_total)])).is_err());

    let mut mismatched_body = bson_string("x");
    mismatched_body.extend_from_slice(&scope);
    mismatched_body.push(0);
    let mismatched_total = 4 + mismatched_body.len();
    let mut mismatched = Vec::new();
    mismatched.extend_from_slice(&(mismatched_total as i32).to_le_bytes());
    mismatched.extend_from_slice(&mismatched_body);
    assert!(parse_bson(&document(&[element(0x0F, "c", &mismatched)])).is_err());
}

#[test]
fn enforces_nesting_depth_limit() {
    let mut doc = document(&[]);
    for _ in 0..MAX_DEPTH {
        doc = document(&[element(0x03, "d", &doc)]);
    }
    assert!(parse_bson(&doc).is_ok());
    doc = document(&[element(0x03, "d", &doc)]);
    assert!(parse_bson(&doc).is_err());
}
