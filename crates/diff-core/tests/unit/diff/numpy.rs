//! Unit tests for the NumPy `.npy` parser.
use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn build_npy(version: (u8, u8), header: &str, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"\x93NUMPY");
    bytes.push(version.0);
    bytes.push(version.1);
    if version.0 == 1 {
        bytes.extend_from_slice(&(header.len() as u16).to_le_bytes());
    } else {
        bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
    }
    bytes.extend_from_slice(header.as_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

fn simple_npy(dtype: &str, shape: &str, payload: &[u8]) -> Vec<u8> {
    let header = format!("{{'descr': '{dtype}', 'fortran_order': False, 'shape': {shape}, }}\n");
    build_npy((1, 0), &header, payload)
}

#[test]
fn parses_v1_f32_array() {
    let header = "{'descr': '<f4', 'fortran_order': False, 'shape': (2, 3), }\n";
    let payload: Vec<u8> = (0..24u8).collect();
    let bytes = build_npy((1, 0), header, &payload);
    let value = parse_npy(&bytes).expect("valid npy");
    assert_eq!(value["format"], json!("npy"));
    assert_eq!(value["version"], json!([1, 0]));
    assert_eq!(value["dtype"], json!("<f4"));
    assert_eq!(value["fortran_order"], json!(false));
    assert_eq!(value["shape"], json!([2, 3]));
    assert_eq!(value["element_count"], json!(6));
    assert_eq!(value["data_bytes"], json!(24));
    assert_eq!(value["data_sha256"], json!(sha256_hex(&payload)));
    assert_eq!(value["scalar_type"], json!("F32"));
    assert_eq!(value["stats"]["elements"], json!(6));
    assert_eq!(value["stats"]["finite_count"], json!(6));
}

#[test]
fn parses_v2_big_endian_fortran_order() {
    let header = "{'descr': '>i8', 'fortran_order': True, 'shape': (4,), }\n";
    let payload = vec![0xab; 32];
    let bytes = build_npy((2, 0), header, &payload);
    let value = parse_npy(&bytes).expect("valid npy v2");
    assert_eq!(value["version"], json!([2, 0]));
    assert_eq!(value["dtype"], json!(">i8"));
    assert_eq!(value["fortran_order"], json!(true));
    assert_eq!(value["shape"], json!([4]));
    assert_eq!(value["element_count"], json!(4));
    assert_eq!(value["data_bytes"], json!(32));
    assert_eq!(value["data_sha256"], json!(sha256_hex(&payload)));
}

#[test]
fn parses_v3_unicode_dtype_and_scalar_shape() {
    let header = "{'descr': '<U10', 'fortran_order': False, 'shape': (2,), }\n";
    let payload = vec![0u8; 80];
    let bytes = build_npy((3, 0), header, &payload);
    let value = parse_npy(&bytes).expect("valid npy v3");
    assert_eq!(value["version"], json!([3, 0]));
    assert_eq!(value["dtype"], json!("<U10"));
    assert_eq!(value["element_count"], json!(2));
    assert_eq!(value["data_bytes"], json!(80));

    let scalar = simple_npy("|u1", "()", &[7]);
    let value = parse_npy(&scalar).expect("valid scalar npy");
    assert_eq!(value["shape"], json!([]));
    assert_eq!(value["element_count"], json!(1));
    assert_eq!(value["data_bytes"], json!(1));
    assert_eq!(value["data_sha256"], json!(sha256_hex(&[7])));
}

#[test]
fn computes_itemsizes_for_common_dtypes() {
    let cases: [(&str, usize); 9] = [
        ("|u1", 1),
        ("<i2", 2),
        (">f2", 2),
        ("<f4", 4),
        (">i8", 8),
        ("<c8", 8),
        ("S5", 5),
        ("<U10", 40),
        ("?", 1),
    ];
    for (dtype, size) in cases {
        let payload = vec![0u8; size];
        let bytes = simple_npy(dtype, "(1,)", &payload);
        let value = parse_npy(&bytes).unwrap_or_else(|error| panic!("{dtype}: {error}"));
        assert_eq!(value["dtype"], json!(dtype));
        assert_eq!(value["data_bytes"], json!(size as u64));
    }
}

#[test]
fn parses_structured_dtype() {
    let header =
        "{'descr': [('a', '<f4'), ('b', '<i2')], 'fortran_order': False, 'shape': (2,), }\n";
    let payload = vec![1u8; 12];
    let bytes = build_npy((1, 0), header, &payload);
    let value = parse_npy(&bytes).expect("structured dtype");
    assert_eq!(value["dtype"], json!([["a", "<f4"], ["b", "<i2"]]));
    assert_eq!(value["element_count"], json!(2));
    assert_eq!(value["data_bytes"], json!(12));

    let header = "{'descr': [('a', '<f4', (3,))], 'fortran_order': False, 'shape': (2,), }\n";
    let payload = vec![2u8; 24];
    let bytes = build_npy((1, 0), header, &payload);
    let value = parse_npy(&bytes).expect("structured subarray dtype");
    assert_eq!(value["element_count"], json!(2));
    assert_eq!(value["data_bytes"], json!(24));
}

#[test]
fn parses_zero_length_array() {
    let bytes = simple_npy("<f4", "(0, 3)", &[]);
    let value = parse_npy(&bytes).expect("zero length array");
    assert_eq!(value["shape"], json!([0, 3]));
    assert_eq!(value["element_count"], json!(0));
    assert_eq!(value["data_bytes"], json!(0));
    assert_eq!(value["data_sha256"], json!(sha256_hex(&[])));
}

#[test]
fn allows_escaped_string_and_alternate_quotes() {
    let header = r#"{'descr': '\x3cf4', "fortran_order": False, 'shape': (1,), }"#;
    let payload = [0u8; 4];
    let bytes = build_npy((1, 0), header, &payload);
    let value = parse_npy(&bytes).expect("escaped descr");
    assert_eq!(value["dtype"], json!("<f4"));
    assert_eq!(value["data_bytes"], json!(4));
}

#[test]
fn rejects_bad_magic_and_versions() {
    assert!(parse_npy(b"not npy at all").is_err());
    assert!(parse_npy(b"\x93NUMPY\x01").is_err());

    let header = "{'descr': '<f4', 'fortran_order': False, 'shape': (1,), }\n";
    let payload = [0u8; 4];
    for version in [(1, 1), (2, 1), (3, 1), (4, 0), (0, 0)] {
        let bytes = build_npy(version, header, &payload);
        assert!(
            parse_npy(&bytes).is_err(),
            "version {}.{} should be rejected",
            version.0,
            version.1
        );
    }
}

#[test]
fn rejects_truncated_and_oversized_headers() {
    let header = "{'descr': '<f4', 'fortran_order': False, 'shape': (1,), }\n";
    let payload = [0u8; 4];
    let mut truncated = build_npy((1, 0), header, &payload);
    truncated.truncate(12);
    assert!(parse_npy(&truncated).is_err());

    let mut bad_v3_utf8 = Vec::new();
    bad_v3_utf8.extend_from_slice(b"\x93NUMPY\x03\x00");
    bad_v3_utf8.extend_from_slice(&3u32.to_le_bytes());
    bad_v3_utf8.extend_from_slice(&[0xff, b'\n', b' ']);
    assert!(parse_npy(&bad_v3_utf8).is_err());

    let mut oversized = Vec::new();
    oversized.extend_from_slice(b"\x93NUMPY\x02\x00");
    oversized.extend_from_slice(&((MAX_HEADER_LEN + 1) as u32).to_le_bytes());
    oversized.extend(std::iter::repeat_n(b' ', 64));
    assert!(parse_npy(&oversized).is_err());
}

#[test]
fn rejects_arbitrary_code_in_header() {
    let header =
        "{'descr': __import__('os').system('echo hi'), 'fortran_order': False, 'shape': (1,), }\n";
    let bytes = build_npy((1, 0), header, &[0u8; 4]);
    let error = parse_npy(&bytes).expect_err("code must be rejected");
    assert!(error.contains("identifier") || error.contains("unexpected"));
}

#[test]
fn rejects_malformed_header_fields() {
    let payload = [0u8; 8];
    let bad_headers = [
        "{'descr': '<f4', 'shape': (1,), }\n", // missing fortran_order
        "{'descr': '<f4', 'fortran_order': False, }\n", // missing shape
        "{'fortran_order': False, 'shape': (1,), }\n", // missing descr
        "{'descr': '<f4', 'fortran_order': 0, 'shape': (1,), }\n", // wrong bool
        "{'descr': '<f4', 'fortran_order': False, 'shape': [1], }\n", // list shape
        "{'descr': '<f4', 'fortran_order': False, 'shape': (-1,), }\n", // negative
        "{'descr': '<f4', 'fortran_order': False, 'shape': (1.0,), }\n", // float
        "{'descr': '<f4', 'fortran_order': False, 'shape': (1,), 'extra': 1 }\n",
        "{'descr': '<f4', 'fortran_order': False, 'shape': (1,), 'shape': (1,), }\n",
        "{'descr': '<f4', 'fortran_order': False, 'shape': (1,), } trailing\n",
        "{'descr': '<f4' 'fortran_order': False, 'shape': (1,), }\n", // missing comma
        "{'descr': '<f4', 'fortran_order': False, 'shape': (1,), \n", // unterminated
        "{'descr': '<f4', 'fortran_order': False, 'shape': (1,), ",   // unterminated
    ];
    for header in bad_headers {
        let bytes = build_npy((1, 0), header, &payload);
        assert!(parse_npy(&bytes).is_err(), "header should fail: {header}");
    }
}

#[test]
fn rejects_invalid_dtype_and_payload_mismatch() {
    let bad_dtypes = ["<x4", "", "<f4junk", "<U0", "<V", "<U18446744073709551616"];
    for dtype in bad_dtypes {
        let bytes = simple_npy(dtype, "(1,)", &[0u8; 4]);
        assert!(parse_npy(&bytes).is_err(), "dtype '{dtype}' should fail");
    }

    let short = simple_npy("<f4", "(2,)", &[0u8; 4]);
    assert!(parse_npy(&short).is_err());
    let long = simple_npy("<f4", "(2,)", &[0u8; 12]);
    assert!(parse_npy(&long).is_err());

    let overflow = simple_npy("<f4", "(18446744073709551615, 2)", &[]);
    assert!(parse_npy(&overflow).is_err());

    let negative_structured =
        "{'descr': [('a', '<f4')], 'fortran_order': False, 'shape': (-2,), }\n";
    assert!(parse_npy(&build_npy((1, 0), negative_structured, &[])).is_err());
    let malformed_structured = [
        "{'descr': [], 'fortran_order': False, 'shape': (1,), }\n",
        "{'descr': [('a',)], 'fortran_order': False, 'shape': (1,), }\n",
        "{'descr': [(1, '<f4')], 'fortran_order': False, 'shape': (1,), }\n",
        "{'descr': {'a': '<f4'}, 'fortran_order': False, 'shape': (1,), }\n",
    ];
    for header in malformed_structured {
        assert!(
            parse_npy(&build_npy((1, 0), header, &[0u8; 4])).is_err(),
            "header should fail: {header}"
        );
    }
}
