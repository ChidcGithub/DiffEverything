//! Unit tests for the safetensors parser.
use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn build_safetensors(header: &str, data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&(header.len() as u64).to_le_bytes());
    bytes.extend_from_slice(header.as_bytes());
    bytes.extend_from_slice(data);
    bytes
}

fn parse_header(header: &str, data: &[u8]) -> Result<Value, String> {
    parse_safetensors(&build_safetensors(header, data))
}

#[test]
fn parses_tensors_and_metadata() {
    let header = r#"{"b":{"dtype":"I8","shape":[2],"data_offsets":[16,18]},"a":{"dtype":"F32","shape":[2,2],"data_offsets":[0,16]},"__metadata__":{"format":"pt","author":"test"}}"#;
    let data: Vec<u8> = (0..18u8).collect();
    let bytes = build_safetensors(header, &data);
    let value = parse_safetensors(&bytes).expect("valid safetensors");
    assert_eq!(value["format"], json!("safetensors"));
    assert_eq!(value["header_len"], json!(header.len() as u64));
    assert_eq!(value["metadata"], json!({"format": "pt", "author": "test"}));

    let tensors = value["tensors"].as_object().expect("tensors object");
    let keys: Vec<&str> = tensors.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["a", "b"]);

    let a = &tensors["a"];
    assert_eq!(a["dtype"], json!("F32"));
    assert_eq!(a["shape"], json!([2, 2]));
    assert_eq!(a["data_offsets"], json!([0, 16]));
    assert_eq!(a["bytes"], json!(16));
    assert_eq!(a["sha256"], json!(sha256_hex(&data[0..16])));
    assert_eq!(a["element_count"], json!(4));
    assert_eq!(a["stats"]["elements"], json!(4));
    assert_eq!(a["stats"]["finite_count"], json!(4));

    let b = &tensors["b"];
    assert_eq!(b["dtype"], json!("I8"));
    assert_eq!(b["shape"], json!([2]));
    assert_eq!(b["data_offsets"], json!([16, 18]));
    assert_eq!(b["bytes"], json!(2));
    assert_eq!(b["sha256"], json!(sha256_hex(&data[16..18])));
    assert_eq!(b["stats"]["elements"], json!(2));

    assert_eq!(value["summary"]["tensor_count"], json!(2));
    assert_eq!(value["summary"]["total_parameters"], json!(6));
    assert_eq!(value["summary"]["total_bytes"], json!(18));
    assert_eq!(value["summary"]["dtype_counts"], json!({"F32": 1, "I8": 1}));
}

#[test]
fn omits_null_metadata_and_accepts_space_padded_header() {
    let header = r#"{"w":{"dtype":"F16","shape":[1,2],"data_offsets":[0,4]}}"#;
    let padded = format!("{header}        ");
    let data = [1u8, 2, 3, 4];
    let value = parse_header(&padded, &data).expect("padded header");
    assert_eq!(value["metadata"], Value::Null);
    assert_eq!(value["header_len"], json!(padded.len() as u64));
    assert_eq!(value["tensors"]["w"]["sha256"], json!(sha256_hex(&data)));
}

#[test]
fn hashes_zero_byte_tensor() {
    let header = r#"{"empty":{"dtype":"F32","shape":[0],"data_offsets":[4,4]}}"#;
    let data = [9u8, 8, 7, 6];
    let value = parse_header(header, &data).expect("zero-size tensor");
    let empty = &value["tensors"]["empty"];
    assert_eq!(empty["bytes"], json!(0));
    assert_eq!(empty["data_offsets"], json!([4, 4]));
    assert_eq!(empty["sha256"], json!(sha256_hex(&[])));
}

#[test]
fn rejects_truncated_or_oversized_headers() {
    assert!(parse_safetensors(b"short").is_err());

    let mut zero_len = 0u64.to_le_bytes().to_vec();
    zero_len.extend_from_slice(b"{}");
    assert!(parse_safetensors(&zero_len).is_err());

    let mut truncated = 100u64.to_le_bytes().to_vec();
    truncated.extend_from_slice(b"{\"a\":{}}");
    assert!(parse_safetensors(&truncated).is_err());

    let mut oversized = (MAX_HEADER_LEN + 1).to_le_bytes().to_vec();
    oversized.extend_from_slice(b"{}");
    assert!(parse_safetensors(&oversized).is_err());

    let mut invalid_utf8 = 2u64.to_le_bytes().to_vec();
    invalid_utf8.extend_from_slice(&[0xff, 0xff]);
    assert!(parse_safetensors(&invalid_utf8).is_err());

    let mut bad_json = 3u64.to_le_bytes().to_vec();
    bad_json.extend_from_slice(b"{  ");
    assert!(parse_safetensors(&bad_json).is_err());

    let data = [0u8; 8];
    assert!(parse_header("[]", &data).is_err());
    assert!(parse_header("\"text\"", &data).is_err());
}

#[test]
fn rejects_malformed_metadata_and_entries() {
    let data = [0u8; 16];
    let bad_headers = [
        r#"{"__metadata__": []}"#,
        r#"{"__metadata__": "nope"}"#,
        r#"{"a": 1}"#,
        r#"{"a": {"shape": [1], "data_offsets": [0, 4]}}"#,
        r#"{"a": {"dtype": 3, "shape": [1], "data_offsets": [0, 4]}}"#,
        r#"{"a": {"dtype": "", "shape": [1], "data_offsets": [0, 4]}}"#,
        r#"{"a": {"dtype": "F32", "data_offsets": [0, 4]}}"#,
        r#"{"a": {"dtype": "F32", "shape": 1, "data_offsets": [0, 4]}}"#,
        r#"{"a": {"dtype": "F32", "shape": [-1], "data_offsets": [0, 4]}}"#,
        r#"{"a": {"dtype": "F32", "shape": [1.5], "data_offsets": [0, 4]}}"#,
        r#"{"a": {"dtype": "F32", "shape": ["1"], "data_offsets": [0, 4]}}"#,
        r#"{"a": {"dtype": "F32", "shape": [1]}}"#,
        r#"{"a": {"dtype": "F32", "shape": [1], "data_offsets": [0]}}"#,
        r#"{"a": {"dtype": "F32", "shape": [1], "data_offsets": [0, 4, 8]}}"#,
        r#"{"a": {"dtype": "F32", "shape": [1], "data_offsets": [-1, 4]}}"#,
        r#"{"a": {"dtype": "F32", "shape": [1], "data_offsets": [0, 4.0]}}"#,
        r#"{"a": {"dtype": "F32", "shape": [1], "data_offsets": [8, 4]}}"#,
        r#"{"a": {"dtype": "F32", "shape": [1], "data_offsets": [0, 20]}}"#,
    ];
    for header in bad_headers {
        assert!(
            parse_header(header, &data).is_err(),
            "header should fail: {header}"
        );
    }
}

#[test]
fn rejects_overlapping_tensor_ranges() {
    let data = [0u8; 16];
    let header = r#"{"a":{"dtype":"F32","shape":[2],"data_offsets":[0,8]},"b":{"dtype":"F32","shape":[2],"data_offsets":[4,12]}}"#;
    let error = parse_header(header, &data).expect_err("overlap rejected");
    assert!(error.contains("overlapping"));
}
