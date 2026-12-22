//! Unit tests for the MATLAB `.mat` parser with synthesized v4/v5/v7.3 files.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Write as _;

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn push_u32(out: &mut Vec<u8>, value: u32, endian: Endian) {
    match endian {
        Endian::Little => out.extend_from_slice(&value.to_le_bytes()),
        Endian::Big => out.extend_from_slice(&value.to_be_bytes()),
    }
}

fn push_u64(out: &mut Vec<u8>, value: u64, endian: Endian) {
    match endian {
        Endian::Little => out.extend_from_slice(&value.to_le_bytes()),
        Endian::Big => out.extend_from_slice(&value.to_be_bytes()),
    }
}

fn push_i32(out: &mut Vec<u8>, value: i32, endian: Endian) {
    push_u32(out, value as u32, endian);
}

/// Builds a MATLAB v5 data element. Small data elements (<=4 bytes) are
/// encoded in the compact form when `allow_small` is set; regular elements are
/// padded to an 8-byte boundary.
fn sub_element(mdtype: u32, data: &[u8], endian: Endian, allow_small: bool) -> Vec<u8> {
    if allow_small && data.len() <= 4 {
        let word = ((data.len() as u32) << 16) | mdtype;
        let mut out = Vec::new();
        push_u32(&mut out, word, endian);
        let mut padded = [0u8; 4];
        padded[..data.len()].copy_from_slice(data);
        out.extend_from_slice(&padded);
        return out;
    }
    let mut out = Vec::new();
    push_u32(&mut out, mdtype, endian);
    push_u32(&mut out, data.len() as u32, endian);
    out.extend_from_slice(data);
    let remainder = data.len() % 8;
    if remainder != 0 {
        out.resize(out.len() + (8 - remainder), 0);
    }
    out
}

/// Builds a top-level element without post-data padding (miCOMPRESSED is not
/// padded, and miMATRIX content is already 8-byte aligned).
fn top_element(mdtype: u32, data: &[u8], endian: Endian) -> Vec<u8> {
    let mut out = Vec::new();
    push_u32(&mut out, mdtype, endian);
    push_u32(&mut out, data.len() as u32, endian);
    out.extend_from_slice(data);
    out
}

fn encode_f64(values: &[f64], endian: Endian) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        let bytes = value.to_bits().to_le_bytes();
        let mut array = [0u8; 8];
        array.copy_from_slice(&bytes);
        match endian {
            Endian::Little => out.extend_from_slice(&array),
            Endian::Big => {
                array.reverse();
                out.extend_from_slice(&array);
            }
        }
    }
    out
}

fn encode_i32_values(values: &[i32], endian: Endian) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        push_i32(&mut out, *value, endian);
    }
    out
}

fn encode_i16_values(values: &[i16], endian: Endian) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        match endian {
            Endian::Little => out.extend_from_slice(&value.to_le_bytes()),
            Endian::Big => out.extend_from_slice(&value.to_be_bytes()),
        }
    }
    out
}

fn matrix_header_bytes(
    name: &str,
    class_code: u32,
    logical: bool,
    complex: bool,
    dims: &[i32],
    endian: Endian,
) -> Vec<u8> {
    let mut content = Vec::new();
    let mut flags = class_code;
    if logical {
        flags |= 0x0200;
    }
    if complex {
        flags |= 0x0800;
    }
    let mut flags_data = Vec::new();
    push_u32(&mut flags_data, flags, endian);
    push_u32(&mut flags_data, 0, endian);
    content.extend_from_slice(&sub_element(MI_UINT32, &flags_data, endian, true));
    let dims_data = encode_i32_values(dims, endian);
    content.extend_from_slice(&sub_element(MI_INT32, &dims_data, endian, true));
    content.extend_from_slice(&sub_element(MI_INT8, name.as_bytes(), endian, true));
    content
}

fn matrix_element(
    name: &str,
    class_code: u32,
    logical: bool,
    complex: bool,
    dims: &[i32],
    tail: &[u8],
    endian: Endian,
) -> Vec<u8> {
    let mut content = matrix_header_bytes(name, class_code, logical, complex, dims, endian);
    content.extend_from_slice(tail);
    top_element(MI_MATRIX, &content, endian)
}

#[allow(clippy::too_many_arguments)]
fn numeric_matrix(
    name: &str,
    class_code: u32,
    data_mdtype: u32,
    logical: bool,
    complex: bool,
    dims: &[i32],
    real: &[u8],
    imag: &[u8],
    endian: Endian,
) -> Vec<u8> {
    let mut tail = sub_element(data_mdtype, real, endian, true);
    if complex {
        tail.extend_from_slice(&sub_element(data_mdtype, imag, endian, true));
    }
    matrix_element(name, class_code, logical, complex, dims, &tail, endian)
}

fn char_matrix(name: &str, text: &str, endian: Endian) -> Vec<u8> {
    let dims = [1, text.chars().count() as i32];
    let tail = sub_element(MI_UTF8, text.as_bytes(), endian, true);
    matrix_element(name, MX_CHAR_CLASS, false, false, &dims, &tail, endian)
}

fn v5_header(endian: Endian) -> Vec<u8> {
    let mut header = vec![0u8; 128];
    let description = b"MATLAB 5.0 MAT-file, Platform: unit test, Created by tests";
    header[..description.len()].copy_from_slice(description);
    // subsystem data offset remains zero
    match endian {
        Endian::Little => {
            header[124..126].copy_from_slice(&0x0100u16.to_le_bytes());
            header[126..128].copy_from_slice(b"IM");
        }
        Endian::Big => {
            header[124..126].copy_from_slice(&0x0100u16.to_be_bytes());
            header[126..128].copy_from_slice(b"MI");
        }
    }
    header
}

fn v5_file(variables: &[Vec<u8>], endian: Endian) -> Vec<u8> {
    let mut bytes = v5_header(endian);
    for variable in variables {
        bytes.extend_from_slice(variable);
    }
    bytes
}

fn compress_zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).expect("compress");
    encoder.finish().expect("finish compression")
}

fn compressed_matrix(matrix: Vec<u8>, endian: Endian) -> Vec<u8> {
    let compressed = compress_zlib(&matrix);
    top_element(MI_COMPRESSED, &compressed, endian)
}

#[test]
fn parses_v5_numeric_char_and_logical_arrays() {
    let values = [1.5f64, 2.5, 3.5, 4.5];
    let real = encode_f64(&values, Endian::Little);
    let double = numeric_matrix(
        "a",
        MX_DOUBLE_CLASS,
        MI_DOUBLE,
        false,
        false,
        &[2, 2],
        &real,
        &[],
        Endian::Little,
    );
    let logical_data = [0u8, 1, 0, 1];
    let logical = numeric_matrix(
        "mask",
        MX_UINT8_CLASS,
        MI_UINT8,
        true,
        false,
        &[1, 4],
        &logical_data,
        &[],
        Endian::Little,
    );
    let text = char_matrix("label", "hello", Endian::Little);
    let bytes = v5_file(&[double, logical, text], Endian::Little);
    let value = parse_mat(&bytes).expect("valid v5 MAT");
    assert_eq!(value["format"], "mat");
    assert_eq!(value["version"], "5");
    assert_eq!(value["endianness"], "little");
    assert_eq!(value["variable_count"], 3);
    assert_eq!(
        value["header"]["description"],
        "MATLAB 5.0 MAT-file, Platform: unit test, Created by tests"
    );
    assert_eq!(value["header"]["header_version"], json!([1, 0]));

    let a = &value["variables"]["a"];
    assert_eq!(a["class"], "double");
    assert_eq!(a["dims"], json!([2, 2]));
    assert_eq!(a["element_count"], 4);
    assert_eq!(a["data_type"], "double");
    assert_eq!(a["data_sha256"], sha256_hex(&real));
    assert_eq!(a["values"], json!([1.5, 2.5, 3.5, 4.5]));
    assert_eq!(a["values_omitted"], false);
    assert_eq!(a["sampled"], false);
    assert_eq!(a["stats"]["elements"], 4);
    assert_eq!(a["stats"]["min"], 1.5);
    assert_eq!(a["stats"]["max"], 4.5);
    assert_eq!(a["stats"]["mean"], 3.0);

    let mask = &value["variables"]["mask"];
    assert_eq!(mask["class"], "logical");
    assert_eq!(mask["logical"], true);
    assert_eq!(mask["values"], json!([false, true, false, true]));

    let label = &value["variables"]["label"];
    assert_eq!(label["class"], "char");
    assert_eq!(label["dims"], json!([1, 5]));
    assert_eq!(label["value"], "hello");
    assert_eq!(label["data_sha256"], sha256_hex(b"hello"));

    let serialized = serde_json::to_string(&value).expect("serialize");
    let second = parse_mat(&bytes).expect("deterministic");
    assert_eq!(
        serialized,
        serde_json::to_string(&second).expect("serialize second")
    );
}

#[test]
fn parses_v5_big_endian_and_compressed_variables() {
    let values = [-1.0f64, 2.0];
    let real = encode_f64(&values, Endian::Big);
    let matrix = numeric_matrix(
        "be",
        MX_DOUBLE_CLASS,
        MI_DOUBLE,
        false,
        false,
        &[1, 2],
        &real,
        &[],
        Endian::Big,
    );
    let compressed = compressed_matrix(matrix.clone(), Endian::Big);
    let bytes = v5_file(&[compressed], Endian::Big);
    let value = parse_mat(&bytes).expect("big-endian compressed MAT");
    assert_eq!(value["endianness"], "big");
    assert!(value["decompressed_bytes"].as_u64().unwrap_or(0) > 0);
    let variable = &value["variables"]["be"];
    assert_eq!(variable["dims"], json!([1, 2]));
    assert_eq!(variable["values"], json!([-1.0, 2.0]));
    assert_eq!(variable["data_sha256"], sha256_hex(&real));

    // Uncompressed big-endian numeric and int16 values.
    let i16_values = [1i16, -2, 3];
    let i16_bytes = encode_i16_values(&i16_values, Endian::Big);
    let int_matrix = numeric_matrix(
        "ints",
        MX_INT16_CLASS,
        MI_INT16,
        false,
        false,
        &[1, 3],
        &i16_bytes,
        &[],
        Endian::Big,
    );
    let bytes = v5_file(&[int_matrix], Endian::Big);
    let value = parse_mat(&bytes).expect("big-endian int16 MAT");
    let ints = &value["variables"]["ints"];
    assert_eq!(ints["class"], "int16");
    assert_eq!(ints["values"], json!([1, -2, 3]));
    assert_eq!(ints["stats"]["min"], -2.0);
    assert_eq!(ints["stats"]["max"], 3.0);

    // Corrupt compressed payload fails cleanly.
    let mut corrupt = v5_file(&[compressed_matrix(matrix, Endian::Big)], Endian::Big);
    let last = corrupt.len().saturating_sub(1);
    if let Some(byte) = corrupt.get_mut(last) {
        *byte ^= 0xFF;
    }
    assert!(parse_mat(&corrupt).is_err());
}

#[test]
fn parses_v5_struct_and_cell_arrays() {
    let scalar = numeric_matrix(
        "x",
        MX_DOUBLE_CLASS,
        MI_DOUBLE,
        false,
        false,
        &[1, 1],
        &encode_f64(&[7.0], Endian::Little),
        &[],
        Endian::Little,
    );
    let string = char_matrix("y", "hi", Endian::Little);
    // Struct fields: x and y (field name length 4).
    let mut tail = Vec::new();
    let field_name_len = 4u32;
    let mut length_data = Vec::new();
    push_u32(&mut length_data, field_name_len, Endian::Little);
    tail.extend_from_slice(&sub_element(MI_INT32, &length_data, Endian::Little, true));
    let mut names = Vec::new();
    for field in ["x", "y"] {
        let mut padded = [0u8; 4];
        padded[..field.len()].copy_from_slice(field.as_bytes());
        names.extend_from_slice(&padded);
    }
    tail.extend_from_slice(&sub_element(MI_INT8, &names, Endian::Little, true));
    // Nested elements have empty names.
    let nested_x = numeric_matrix(
        "",
        MX_DOUBLE_CLASS,
        MI_DOUBLE,
        false,
        false,
        &[1, 1],
        &encode_f64(&[7.0], Endian::Little),
        &[],
        Endian::Little,
    );
    let nested_y = char_matrix("", "hi", Endian::Little);
    tail.extend_from_slice(&nested_x);
    tail.extend_from_slice(&nested_y);
    let mut struct_matrix =
        matrix_header_bytes("st", MX_STRUCT_CLASS, false, false, &[1, 1], Endian::Little);
    struct_matrix.extend_from_slice(&tail);
    let struct_element = top_element(MI_MATRIX, &struct_matrix, Endian::Little);

    // Cell containing a double scalar and the struct.
    let cell_scalar = numeric_matrix(
        "",
        MX_DOUBLE_CLASS,
        MI_DOUBLE,
        false,
        false,
        &[1, 1],
        &encode_f64(&[42.0], Endian::Little),
        &[],
        Endian::Little,
    );
    let mut cell_tail = cell_scalar;
    cell_tail.extend_from_slice(&struct_element);
    let cell = matrix_element(
        "c",
        MX_CELL_CLASS,
        false,
        false,
        &[1, 2],
        &cell_tail,
        Endian::Little,
    );
    let bytes = v5_file(&[struct_element, cell, scalar, string], Endian::Little);
    let value = parse_mat(&bytes).expect("struct/cell MAT");
    let st = &value["variables"]["st"];
    assert_eq!(st["class"], "struct");
    assert_eq!(st["fields"], json!(["x", "y"]));
    assert_eq!(st["element_count"], 1);
    assert_eq!(st["elements"][0]["x"]["class"], "double");
    assert_eq!(st["elements"][0]["x"]["values"], json!([7.0]));
    assert_eq!(st["elements"][0]["y"]["class"], "char");
    assert_eq!(st["elements"][0]["y"]["value"], "hi");

    let c = &value["variables"]["c"];
    assert_eq!(c["class"], "cell");
    assert_eq!(c["dims"], json!([1, 2]));
    let cell_elements = c["elements"].as_array().expect("cell elements");
    assert_eq!(cell_elements.len(), 2);
    assert_eq!(cell_elements[0]["class"], "double");
    assert_eq!(cell_elements[0]["values"], json!([42.0]));
    assert_eq!(cell_elements[1]["class"], "struct");
    assert_eq!(cell_elements[1]["fields"], json!(["x", "y"]));
}

#[test]
fn parses_v5_complex_sparse_and_samples_large_arrays() {
    let real = encode_f64(&[1.0, 3.0], Endian::Little);
    let imag = encode_f64(&[-2.0, 4.0], Endian::Little);
    let complex_matrix = numeric_matrix(
        "z",
        MX_DOUBLE_CLASS,
        MI_DOUBLE,
        false,
        true,
        &[1, 2],
        &real,
        &imag,
        Endian::Little,
    );

    let ir = encode_i32_values(&[0, 1], Endian::Little);
    let jc = encode_i32_values(&[0, 1, 2], Endian::Little);
    let sparse_data = encode_f64(&[5.0, 6.0], Endian::Little);
    let mut sparse_tail = sub_element(MI_INT32, &ir, Endian::Little, true);
    sparse_tail.extend_from_slice(&sub_element(MI_INT32, &jc, Endian::Little, true));
    sparse_tail.extend_from_slice(&sub_element(MI_DOUBLE, &sparse_data, Endian::Little, true));
    let sparse = matrix_element(
        "S",
        MX_SPARSE_CLASS,
        false,
        false,
        &[2, 2],
        &sparse_tail,
        Endian::Little,
    );

    let large_values: Vec<f64> = (0..300).map(|value| value as f64).collect();
    let large_real = encode_f64(&large_values, Endian::Little);
    let large = numeric_matrix(
        "big",
        MX_DOUBLE_CLASS,
        MI_DOUBLE,
        false,
        false,
        &[300, 1],
        &large_real,
        &[],
        Endian::Little,
    );
    let bytes = v5_file(&[complex_matrix, sparse, large], Endian::Little);
    let value = parse_mat(&bytes).expect("complex/sparse/large MAT");

    let z = &value["variables"]["z"];
    assert_eq!(z["complex"], true);
    assert_eq!(
        z["values"],
        json!([
            {"real": 1.0, "imag": -2.0},
            {"real": 3.0, "imag": 4.0}
        ])
    );
    assert_eq!(z["data_sha256"], sha256_hex_chunks(&[&real, &imag]));
    assert_eq!(z["stats"]["min"], 1.0);
    assert_eq!(z["imag_stats"]["max"], 4.0);

    let s = &value["variables"]["S"];
    assert_eq!(s["class"], "sparse");
    assert_eq!(s["nnz"], 2);
    assert_eq!(s["row_index_count"], 2);
    assert_eq!(s["column_pointer_count"], 3);
    assert_eq!(s["row_indices"], json!([0, 1]));
    assert_eq!(s["column_pointers"], json!([0, 1, 2]));
    assert_eq!(s["values"], json!([5.0, 6.0]));
    assert_eq!(s["data_sha256"], sha256_hex(&sparse_data));
    assert_eq!(s["stats"]["mean"], 5.5);

    let big = &value["variables"]["big"];
    assert_eq!(big["element_count"], 300);
    assert_eq!(big["values_omitted"], true);
    assert!(big.get("values").is_none());
    assert_eq!(big["sampled"], true);
    assert_eq!(big["data_sha256"], sha256_hex(&large_real));
    assert_eq!(big["stats"]["elements"], 300);
    assert_eq!(big["stats"]["min"], 0.0);
    assert_eq!(big["stats"]["max"], 299.0);
}

fn sha256_hex_chunks(chunks: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for chunk in chunks {
        hasher.update(chunk);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn v4_header_bytes(
    endian: Endian,
    mopt: i32,
    rows: i32,
    cols: i32,
    imagf: i32,
    name: &str,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    push_i32(&mut bytes, mopt, endian);
    push_i32(&mut bytes, rows, endian);
    push_i32(&mut bytes, cols, endian);
    push_i32(&mut bytes, imagf, endian);
    let namelen = name.len() + 1;
    push_i32(&mut bytes, namelen as i32, endian);
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(0);
    bytes
}

#[test]
fn parses_v4_numeric_char_and_big_endian_matrices() {
    let mut little = v4_header_bytes(Endian::Little, 0, 1, 2, 0, "a");
    little.extend_from_slice(&encode_f64(&[1.5, 2.5], Endian::Little));

    let mut ch = v4_header_bytes(Endian::Little, 51, 1, 3, 0, "c");
    ch.extend_from_slice(b"abc");

    let mut bytes = little;
    bytes.extend_from_slice(&ch);
    let value = parse_mat(&bytes).expect("v4 MAT");
    assert_eq!(value["version"], "4");
    assert_eq!(value["endianness"], "little");
    assert_eq!(value["variable_count"], 2);
    assert_eq!(value["variables"]["a"]["class"], "double");
    assert_eq!(value["variables"]["a"]["dims"], json!([1, 2]));
    assert_eq!(value["variables"]["a"]["values"], json!([1.5, 2.5]));
    assert_eq!(value["variables"]["c"]["class"], "char");
    assert_eq!(value["variables"]["c"]["value"], "abc");

    let mut big = v4_header_bytes(Endian::Big, 1000, 2, 1, 0, "b");
    big.extend_from_slice(&encode_f64(&[3.5, 4.5], Endian::Big));
    let big_value = parse_mat(&big).expect("big-endian v4 MAT");
    assert_eq!(big_value["endianness"], "big");
    assert_eq!(big_value["variables"]["b"]["values"], json!([3.5, 4.5]));

    // Truncated v4 data is rejected.
    let truncated = &bytes[..bytes.len().saturating_sub(4)];
    assert!(parse_mat(truncated).is_err());
    // Extension/structural validation helper accepts the valid stream.
    assert!(looks_like_mat(&bytes));
}

fn hdf5_v0_fixture() -> Vec<u8> {
    let root_addr = 96u64;
    let mut symbol_data = Vec::new();
    push_u64(&mut symbol_data, 128, Endian::Little);
    push_u64(&mut symbol_data, 256, Endian::Little);
    let mut message = vec![0u8; 8];
    message[0..2].copy_from_slice(&17u16.to_le_bytes());
    message[2..4].copy_from_slice(&(symbol_data.len() as u16).to_le_bytes());
    message.extend_from_slice(&symbol_data);
    let mut root_header = vec![0u8; 16];
    root_header[0] = 1;
    root_header[2..4].copy_from_slice(&1u16.to_le_bytes());
    root_header[4..8].copy_from_slice(&1u32.to_le_bytes());
    root_header[8..12].copy_from_slice(&(message.len() as u32).to_le_bytes());
    root_header.extend_from_slice(&message);
    let total_len = root_addr as usize + root_header.len();
    let mut file = HDF5_SIGNATURE.to_vec();
    file.extend_from_slice(&[0, 0, 0, 0, 0, 8, 8, 0]);
    file.extend_from_slice(&4u16.to_le_bytes());
    file.extend_from_slice(&16u16.to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(&512u64.to_le_bytes());
    file.extend_from_slice(&u64::MAX.to_le_bytes());
    file.extend_from_slice(&(total_len as u64).to_le_bytes());
    file.extend_from_slice(&u64::MAX.to_le_bytes());
    file.extend_from_slice(&0u64.to_le_bytes());
    file.extend_from_slice(&root_addr.to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(&[0u8; 16]);
    file.extend_from_slice(&root_header);
    file
}

#[test]
fn parses_v73_hdf5_container_and_matches_existing_hdf5_metadata() {
    let hdf5 = hdf5_v0_fixture();
    let mut bytes = vec![0u8; 512];
    let description = b"MATLAB 7.3 MAT-file, Platform: unit test, HDF5 schema 1.00 .";
    bytes[..description.len()].copy_from_slice(description);
    bytes[126..128].copy_from_slice(b"IM");
    bytes.extend_from_slice(&hdf5);
    assert!(looks_like_mat(&bytes));
    assert!(looks_like_mat_magic(&bytes));
    let value = parse_mat(&bytes).expect("v7.3 MAT");
    assert_eq!(value["format"], "mat");
    assert_eq!(value["version"], "7.3");
    assert!(
        value["header"]["description"]
            .as_str()
            .is_some_and(|text| text.contains("MATLAB 7.3"))
    );
    assert_eq!(value["header"]["hdf5_offset"], 512);
    assert_eq!(value["header"]["hdf5_sha256"], sha256_hex(&hdf5));
    assert_eq!(value["header"]["endianness"], "little");
    assert_eq!(value["hdf5"]["format"], "hdf5");
    assert_eq!(value["hdf5"]["superblock"]["version"], 0);
    assert_eq!(
        value["hdf5"]["root_group"]["object_header"]["symbol_table"]["btree_address"],
        128
    );

    // A generic HDF5 file without the MATLAB user block stays HDF5.
    assert!(!looks_like_mat_magic(&hdf5));
    let mut plain_hdf5 = vec![0u8; 512];
    plain_hdf5.resize(512 + hdf5.len(), 0);
    plain_hdf5[512..512 + hdf5.len()].copy_from_slice(&hdf5);
    assert!(!looks_like_mat_magic(&plain_hdf5));
}

#[test]
fn rejects_malformed_and_bounded_nested_matlab_inputs() {
    // Bad magic/header.
    assert!(parse_mat(b"").is_err());
    assert!(parse_mat(b"not a mat file").is_err());

    // Truncated numeric data: dims say 4 doubles but only one is present.
    let mut bad = matrix_header_bytes(
        "bad",
        MX_DOUBLE_CLASS,
        false,
        false,
        &[1, 4],
        Endian::Little,
    );
    bad.extend_from_slice(&sub_element(
        MI_DOUBLE,
        &encode_f64(&[1.0], Endian::Little),
        Endian::Little,
        true,
    ));
    let bad_matrix = top_element(MI_MATRIX, &bad, Endian::Little);
    let bytes = v5_file(&[bad_matrix], Endian::Little);
    assert!(parse_mat(&bytes).is_err());

    // Truncated tag/data at top level.
    let mut truncated = v5_header(Endian::Little);
    truncated.extend_from_slice(&[14, 0, 0, 0, 80, 0, 0, 0, 1, 2]);
    assert!(parse_mat(&truncated).is_err());

    // Unsupported array class.
    let unsupported = matrix_element("u", 99, false, false, &[1, 1], &[], Endian::Little);
    assert!(parse_mat(&v5_file(&[unsupported], Endian::Little)).is_err());

    // Nesting depth limit via nested cells.
    let mut inner = numeric_matrix(
        "",
        MX_DOUBLE_CLASS,
        MI_DOUBLE,
        false,
        false,
        &[1, 1],
        &encode_f64(&[1.0], Endian::Little),
        &[],
        Endian::Little,
    );
    for _ in 0..(MAX_RECURSION_DEPTH + 2) {
        inner = matrix_element(
            "",
            MX_CELL_CLASS,
            false,
            false,
            &[1, 1],
            &inner,
            Endian::Little,
        );
    }
    let outer = matrix_element(
        "deep",
        MX_CELL_CLASS,
        false,
        false,
        &[1, 1],
        &inner,
        Endian::Little,
    );
    let error = parse_mat(&v5_file(&[outer], Endian::Little)).expect_err("depth limit");
    assert!(
        error.contains("nesting") || error.contains("depth"),
        "{error}"
    );

    // Invalid compressed payload.
    let compressed = top_element(MI_COMPRESSED, b"not zlib", Endian::Little);
    assert!(parse_mat(&v5_file(&[compressed], Endian::Little)).is_err());
}

#[test]
fn mat_survives_generic_malformed_corpus() {
    let real = encode_f64(&[1.0, 2.0], Endian::Little);
    let matrix = numeric_matrix(
        "a",
        MX_DOUBLE_CLASS,
        MI_DOUBLE,
        false,
        false,
        &[2],
        &real,
        &[],
        Endian::Little,
    );
    let seed = v5_file(&[matrix], Endian::Little);
    malicious::audit_parser("mat", &seed, &[], parse_mat);
}
