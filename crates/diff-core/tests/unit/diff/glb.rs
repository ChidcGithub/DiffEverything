//! Unit tests for the bounded glTF Binary 2.0 (`.glb`) parser.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;

use base64::engine::general_purpose::STANDARD as TEST_BASE64;
use serde_json::{Value, json};

const JSON_CHUNK_TYPE: u32 = 0x4E4F_534A;
const BIN_CHUNK_TYPE: u32 = 0x004E_4942;

fn pad4(bytes: &mut Vec<u8>, pad: u8) {
    while !bytes.len().is_multiple_of(4) {
        bytes.push(pad);
    }
}

fn chunk_payload(chunk_type: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&chunk_type.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn glb_from_chunks(chunks: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (chunk_type, payload) in chunks {
        body.extend_from_slice(&chunk_payload(*chunk_type, payload));
    }
    let total = 12usize
        .checked_add(body.len())
        .expect("test GLB size overflow");
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn glb_from_raw_json(json: &[u8], bin: Option<&[u8]>) -> Vec<u8> {
    let mut chunks = vec![(JSON_CHUNK_TYPE, json.to_vec())];
    if let Some(bin) = bin {
        let mut padded = bin.to_vec();
        pad4(&mut padded, 0);
        chunks.push((BIN_CHUNK_TYPE, padded));
    }
    glb_from_chunks(&chunks)
}

fn glb_from_document(document: &Value, bin: Option<&[u8]>, json_pad: u8) -> Vec<u8> {
    let mut json = serde_json::to_vec(document).expect("serialize test glTF document");
    pad4(&mut json, json_pad);
    glb_from_raw_json(&json, bin)
}

fn sample_document(material_name: &str) -> Value {
    json!({
        "asset": {"version": "2.0", "generator": "diff-everything-test"},
        "scene": 0,
        "scenes": [{"name": "Scene", "nodes": [0]}],
        "nodes": [
            {
                "name": "Root",
                "mesh": 0,
                "children": [1],
                "translation": [1.0, 2.0, 3.0]
            },
            {"name": "Child", "translation": [0.0, 0.0, 1.0]}
        ],
        "meshes": [{
            "name": "Mesh",
            "primitives": [{
                "attributes": {"POSITION": 0},
                "indices": 1,
                "material": 0,
                "mode": 4
            }]
        }],
        "materials": [{"name": material_name}],
        "accessors": [
            {
                "name": "Positions",
                "bufferView": 0,
                "componentType": 5126,
                "count": 3,
                "type": "VEC3",
                "byteOffset": 0
            },
            {
                "name": "Indices",
                "bufferView": 1,
                "componentType": 5123,
                "count": 3,
                "type": "SCALAR",
                "byteOffset": 0
            }
        ],
        "bufferViews": [
            {"name": "PositionView", "buffer": 0, "byteOffset": 0, "byteLength": 36},
            {"name": "IndexView", "buffer": 0, "byteOffset": 36, "byteLength": 6}
        ],
        "buffers": [{"name": "Geometry", "byteLength": 42}]
    })
}

fn sample_bin() -> Vec<u8> {
    let mut bin = Vec::new();
    for value in [
        0.0f32, 0.0, 0.0, // vertex 0
        1.0, 0.0, 0.0, // vertex 1
        0.0, 1.0, 0.0, // vertex 2
    ] {
        bin.extend_from_slice(&value.to_le_bytes());
    }
    for index in [0u16, 1, 2] {
        bin.extend_from_slice(&index.to_le_bytes());
    }
    assert_eq!(bin.len(), 42);
    bin
}

fn hex_sha256(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn assert_error_contains(bytes: &[u8], needle: &str) {
    match parse_glb(bytes) {
        Ok(value) => panic!("expected error containing {needle:?}, parsed {value}"),
        Err(error) => assert!(
            error
                .to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase()),
            "error {error:?} does not contain {needle:?}"
        ),
    }
}

#[test]
fn parses_valid_glb_with_mesh_accessors_materials_and_bin() {
    let document = sample_document("Paint");
    let bin = sample_bin();
    let bytes = glb_from_document(&document, Some(&bin), b' ');
    let value = parse_glb(&bytes).expect("valid GLB should parse");

    assert_eq!(value["format"], "glb");
    assert_eq!(value["document"]["asset"]["version"], "2.0");
    assert_eq!(value["document"]["materials"][0]["name"], "Paint");
    assert_eq!(value["container"]["version"], 2);
    assert_eq!(value["container"]["asset_version"], "2.0");
    assert_eq!(value["container"]["declared_length"], bytes.len() as u64);
    assert_eq!(value["container"]["actual_length"], bytes.len() as u64);
    let chunks = value["container"]["chunks"]
        .as_array()
        .expect("chunks array");
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0]["type"], "JSON");
    assert_eq!(chunks[1]["type"], "BIN");

    let mut padded_bin = bin.clone();
    pad4(&mut padded_bin, 0);
    assert_eq!(
        value["container"]["bin_chunk"]["length"],
        padded_bin.len() as u64
    );
    assert_eq!(
        value["container"]["bin_chunk"]["sha256"],
        hex_sha256(&padded_bin)
    );
    assert_eq!(value["container"]["bin_chunk"]["hash_truncated"], false);

    let summary = &value["summary"];
    assert_eq!(summary["counts"]["scenes"], 1);
    assert_eq!(summary["counts"]["nodes"], 2);
    assert_eq!(summary["counts"]["meshes"], 1);
    assert_eq!(summary["counts"]["materials"], 1);
    assert_eq!(summary["counts"]["accessors"], 2);
    assert_eq!(summary["counts"]["buffer_views"], 2);
    assert_eq!(summary["counts"]["buffers"], 1);
    assert_eq!(summary["counts"]["images"], 0);
    assert_eq!(summary["counts"]["animations"], 0);

    assert_eq!(summary["scenes"][0]["name"], "Scene");
    assert_eq!(summary["scenes"][0]["nodes"], json!([0]));
    assert_eq!(summary["nodes"][0]["name"], "Root");
    assert_eq!(summary["nodes"][1]["name"], "Child");
    assert_eq!(
        summary["nodes"][0]["transform"]["translation"],
        json!([1.0, 2.0, 3.0])
    );
    assert_eq!(summary["node_hierarchy"]["roots"], json!([0]));
    assert_eq!(summary["node_hierarchy"]["edges"], json!([[0, 1]]));
    assert_eq!(summary["node_hierarchy"]["max_depth"], 1);
    assert_eq!(summary["node_hierarchy"]["has_cycle"], false);

    let primitive = &summary["meshes"][0]["primitives"][0];
    assert_eq!(primitive["attributes"]["POSITION"], 0);
    assert_eq!(primitive["attribute_count"], 1);
    assert_eq!(primitive["value_counts"]["POSITION"], 3);
    assert_eq!(primitive["indices"], 1);
    assert_eq!(primitive["indices_value_count"], 3);
    assert_eq!(primitive["material"], 0);
    assert_eq!(primitive["mode"], 4);

    assert_eq!(summary["accessors"][0]["name"], "Positions");
    assert_eq!(summary["accessors"][0]["valid"], true);
    assert_eq!(summary["accessors"][0]["element_bytes"], 12);
    assert_eq!(summary["accessors"][0]["required_bytes"], 36);
    assert_eq!(summary["accessors"][1]["name"], "Indices");
    assert_eq!(summary["accessors"][1]["element_bytes"], 2);
    assert_eq!(summary["accessors"][1]["required_bytes"], 6);
    assert_eq!(summary["buffer_views"][0]["name"], "PositionView");
    assert_eq!(summary["buffers"][0]["name"], "Geometry");

    assert_eq!(summary["buffer_views"][0]["sha256"], hex_sha256(&bin[..36]));
    assert_eq!(
        summary["buffer_views"][1]["sha256"],
        hex_sha256(&bin[36..42])
    );
    assert_eq!(summary["buffer_views"][0]["hash_truncated"], false);
    assert_eq!(summary["buffers"][0]["uri_kind"], "bin");
    assert_eq!(summary["buffers"][0]["bin_padding_bytes"], 2);
}

#[test]
fn reports_semantic_difference_locations_for_json_and_bin_changes() {
    let document_left = sample_document("Paint");
    let bin_left = sample_bin();
    let left = parse_glb(&glb_from_document(&document_left, Some(&bin_left), b' '))
        .expect("valid left GLB");

    // A JSON-only change is reported at the glTF document path.
    let document_right = sample_document("Paint2");
    let right_document = parse_glb(&glb_from_document(&document_right, Some(&bin_left), b' '))
        .expect("valid right GLB");
    let json_diff = crate::diff::structured::compare_values("glb", &left, &right_document, 1_000);
    assert!(
        json_diff
            .changes
            .iter()
            .any(|change| change.path == "$.document.materials[0].name"),
        "{:?}",
        json_diff.changes
    );

    // A BIN change is reported through the derived bufferView and BIN digests
    // without touching the glTF document.
    let mut bin_right = bin_left.clone();
    bin_right[..4].copy_from_slice(&9.0f32.to_le_bytes());
    let right_bin = parse_glb(&glb_from_document(&document_left, Some(&bin_right), b' '))
        .expect("valid right BIN GLB");
    let bin_diff = crate::diff::structured::compare_values("glb", &left, &right_bin, 1_000);
    assert!(
        bin_diff
            .changes
            .iter()
            .any(|change| change.path == "$.summary.buffer_views[0].sha256"),
        "{:?}",
        bin_diff.changes
    );
    assert!(
        bin_diff
            .changes
            .iter()
            .any(|change| change.path == "$.container.bin_chunk.sha256"),
        "{:?}",
        bin_diff.changes
    );
    assert!(
        !bin_diff
            .changes
            .iter()
            .any(|change| change.path.starts_with("$.document")),
        "{:?}",
        bin_diff.changes
    );

    // Changing index data only changes the second bufferView digest.
    let mut index_changed = bin_left.clone();
    index_changed[36] = 2;
    let right_index = parse_glb(&glb_from_document(
        &document_left,
        Some(&index_changed),
        b' ',
    ))
    .expect("valid index-changed GLB");
    let index_diff = crate::diff::structured::compare_values("glb", &left, &right_index, 1_000);
    assert!(
        index_diff
            .changes
            .iter()
            .any(|change| change.path == "$.summary.buffer_views[1].sha256"),
        "{:?}",
        index_diff.changes
    );
    assert!(
        !index_diff
            .changes
            .iter()
            .any(|change| change.path == "$.summary.buffer_views[0].sha256"),
        "{:?}",
        index_diff.changes
    );
}

#[test]
fn handles_embedded_data_uri_buffers_and_images_and_nul_padding() {
    let payload = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let image_bytes = b"\x89PNG\r\n\x1a\nfake-image";
    let encoded_payload = TEST_BASE64.encode(payload);
    let encoded_image = TEST_BASE64.encode(image_bytes);
    let percent_payload = "%00%01%02%03";
    let document = json!({
        "asset": {"version": "2.1"},
        "buffers": [
            {
                "byteLength": payload.len() as u64,
                "uri": format!("data:application/octet-stream;base64,{encoded_payload}")
            },
            {
                "byteLength": 4,
                "uri": format!("data:application/octet-stream,{percent_payload}")
            }
        ],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": payload.len() as u64},
            {"buffer": 1, "byteOffset": 0, "byteLength": 4}
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 1, "type": "VEC3"}
        ],
        "images": [
            {"uri": format!("data:image/png;base64,{encoded_image}")},
            {"uri": "textures/albedo.jpg", "mimeType": "image/jpeg"},
            {"bufferView": 0, "mimeType": "application/octet-stream"}
        ]
    });
    let mut json = serde_json::to_vec(&document).expect("serialize data URI document");
    pad4(&mut json, 0);
    json.extend_from_slice(&[0, 0, 0, 0]);
    let bytes = glb_from_raw_json(&json, None);
    let value = parse_glb(&bytes).expect("data URI GLB should parse");

    assert_eq!(value["container"]["asset_version"], "2.1");
    assert_eq!(value["container"]["bin_chunk"], Value::Null);
    assert_eq!(
        value["container"]["json_chunk"]["trailing_padding_bytes"].as_u64(),
        Some((json.len() - trim_json_padding(&json).len()) as u64)
    );

    let summary = &value["summary"];
    assert_eq!(summary["buffers"][0]["uri_kind"], "data_uri");
    assert_eq!(
        summary["buffers"][0]["data_uri"]["media_type"],
        "application/octet-stream"
    );
    assert_eq!(summary["buffers"][0]["data_uri"]["base64"], true);
    assert_eq!(summary["buffers"][0]["data_uri"]["byte_length"], 12);
    assert_eq!(summary["buffers"][1]["uri_kind"], "data_uri");
    assert_eq!(summary["buffers"][1]["data_uri"]["base64"], false);
    assert_eq!(summary["buffer_views"][0]["source"], "data_uri");
    assert_eq!(summary["buffer_views"][0]["available"], true);
    assert_eq!(summary["buffer_views"][0]["sha256"], hex_sha256(&payload));
    assert_eq!(
        summary["buffer_views"][1]["sha256"],
        hex_sha256(&[0u8, 1, 2, 3])
    );

    let data_image = &summary["images"][0];
    assert_eq!(data_image["uri_kind"], "data_uri");
    assert_eq!(data_image["uri"], Value::Null);
    assert_eq!(data_image["data_uri"]["media_type"], "image/png");
    assert_eq!(data_image["data_uri"]["base64"], true);
    assert_eq!(data_image["data_uri"]["sha256"], hex_sha256(image_bytes));
    assert_eq!(
        data_image["data_uri"]["byte_length"],
        image_bytes.len() as u64
    );

    let external_image = &summary["images"][1];
    assert_eq!(external_image["uri_kind"], "external_uri");
    assert_eq!(external_image["uri"], "textures/albedo.jpg");
    assert_eq!(external_image["data_uri"], Value::Null);
    assert_eq!(external_image["mime_type"], "image/jpeg");

    let embedded_view_image = &summary["images"][2];
    assert_eq!(embedded_view_image["uri_kind"], "buffer_view");
    assert_eq!(embedded_view_image["buffer_view"], 0);
    assert_eq!(
        embedded_view_image["buffer_view_sha256"],
        hex_sha256(&payload)
    );
}

#[test]
fn rejects_malformed_glb_headers_chunks_json_and_accessors() {
    let document = sample_document("Paint");
    let bin = sample_bin();
    let valid = glb_from_document(&document, Some(&bin), b' ');

    // Header errors.
    assert_error_contains(b"glTF", "truncated header");
    let mut wrong_magic = valid.clone();
    wrong_magic[..4].copy_from_slice(b"NOPE");
    assert_error_contains(&wrong_magic, "magic");
    let mut wrong_version = valid.clone();
    wrong_version[4..8].copy_from_slice(&1u32.to_le_bytes());
    assert_error_contains(&wrong_version, "version");
    let mut bad_length = valid.clone();
    bad_length[8..12].copy_from_slice(&((valid.len() - 4) as u32).to_le_bytes());
    assert_error_contains(&bad_length, "declared length");
    let too_short_length = {
        let mut bytes = valid.clone();
        bytes[8..12].copy_from_slice(&4u32.to_le_bytes());
        bytes
    };
    assert_error_contains(&too_short_length, "declared length");

    // Chunk truncation where the declared total still matches (chunk length
    // itself points past the end of the input).
    let truncated_chunk = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&24u32.to_le_bytes());
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&JSON_CHUNK_TYPE.to_le_bytes());
        bytes.extend_from_slice(b"xxxx");
        bytes
    };
    assert_error_contains(&truncated_chunk, "chunk");

    // Chunk order, duplicates, unknown types, zero length and alignment.
    let mut json_padded = serde_json::to_vec(&document).expect("serialize");
    pad4(&mut json_padded, b' ');
    let mut bin_padded = bin.clone();
    pad4(&mut bin_padded, 0);
    let bin_first = glb_from_chunks(&[
        (BIN_CHUNK_TYPE, bin_padded.clone()),
        (JSON_CHUNK_TYPE, json_padded.clone()),
    ]);
    assert_error_contains(&bin_first, "bin chunk");
    let duplicate_json = glb_from_chunks(&[
        (JSON_CHUNK_TYPE, json_padded.clone()),
        (JSON_CHUNK_TYPE, json_padded.clone()),
    ]);
    assert_error_contains(&duplicate_json, "duplicate json");
    let duplicate_bin = glb_from_chunks(&[
        (JSON_CHUNK_TYPE, json_padded.clone()),
        (BIN_CHUNK_TYPE, bin_padded.clone()),
        (BIN_CHUNK_TYPE, bin_padded.clone()),
    ]);
    assert_error_contains(&duplicate_bin, "duplicate bin");
    let unknown_before_json = glb_from_chunks(&[
        (0x1234_5678, vec![0, 0, 0, 0]),
        (JSON_CHUNK_TYPE, json_padded.clone()),
    ]);
    assert_error_contains(&unknown_before_json, "before the json chunk");
    let unknown_between_json_and_bin = glb_from_chunks(&[
        (JSON_CHUNK_TYPE, json_padded.clone()),
        (0x1234_5678, vec![0, 0, 0, 0]),
        (BIN_CHUNK_TYPE, bin_padded.clone()),
    ]);
    assert_error_contains(&unknown_between_json_and_bin, "second chunk");
    let unknown_zero_length = glb_from_chunks(&[
        (JSON_CHUNK_TYPE, json_padded.clone()),
        (0x1234_5678, Vec::new()),
    ]);
    assert_error_contains(&unknown_zero_length, "zero-length");
    let unknown_misaligned = glb_from_chunks(&[
        (JSON_CHUNK_TYPE, json_padded.clone()),
        (0x1234_5678, vec![1, 2, 3]),
    ]);
    assert_error_contains(&unknown_misaligned, "aligned");
    let unknown_truncated = {
        let mut body = chunk_payload(JSON_CHUNK_TYPE, &json_padded);
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        body.extend_from_slice(&[1, 2, 3, 4]);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&((12 + body.len()) as u32).to_le_bytes());
        bytes.extend_from_slice(&body);
        bytes
    };
    assert_error_contains(&unknown_truncated, "chunk");
    let zero_length = glb_from_chunks(&[(JSON_CHUNK_TYPE, Vec::new())]);
    assert_error_contains(&zero_length, "zero-length");
    let misaligned = glb_from_chunks(&[(JSON_CHUNK_TYPE, vec![b'a', b'b', b'c'])]);
    assert_error_contains(&misaligned, "aligned");
    let empty_json = glb_from_chunks(&[(JSON_CHUNK_TYPE, vec![b' '; 4])]);
    assert_error_contains(&empty_json, "empty");
    let invalid_json = glb_from_chunks(&[(JSON_CHUNK_TYPE, b"xxxx".to_vec())]);
    assert_error_contains(&invalid_json, "invalid json");

    // glTF document/version errors.
    for (bad_doc, needle) in [
        (json!([]), "root must be an object"),
        (json!({"asset": {"version": "1.0"}}), "asset.version"),
        (json!({"asset": {"version": "2.x"}}), "asset.version"),
        (json!({"asset": {"version": 2.0}}), "asset.version"),
        (json!({}), "asset"),
        (json!({"asset": {"version": "2.0"}, "nodes": {}}), "nodes"),
    ] {
        let bytes = glb_from_document(&bad_doc, None, b' ');
        assert_error_contains(&bytes, needle);
    }

    // Invalid accessor/bufferView/buffer metadata and bounds.
    let mut bad_accessor = document.clone();
    bad_accessor["accessors"][0]["byteOffset"] = json!(36);
    assert_error_contains(
        &glb_from_document(&bad_accessor, Some(&bin), b' '),
        "accessor",
    );
    let mut bad_count = document.clone();
    bad_count["accessors"][0]["count"] = json!(4);
    assert_error_contains(&glb_from_document(&bad_count, Some(&bin), b' '), "accessor");
    let mut bad_component = document.clone();
    bad_component["accessors"][0]["componentType"] = json!(9999);
    assert_error_contains(
        &glb_from_document(&bad_component, Some(&bin), b' '),
        "componenttype",
    );
    let mut bad_type = document.clone();
    bad_type["accessors"][0]["type"] = json!("VEC9");
    assert_error_contains(&glb_from_document(&bad_type, Some(&bin), b' '), "type");
    let mut bad_view_ref = document.clone();
    bad_view_ref["accessors"][0]["bufferView"] = json!(9);
    assert_error_contains(
        &glb_from_document(&bad_view_ref, Some(&bin), b' '),
        "bufferview",
    );
    let mut bad_view_range = document.clone();
    bad_view_range["bufferViews"][0]["byteLength"] = json!(43);
    assert_error_contains(
        &glb_from_document(&bad_view_range, Some(&bin), b' '),
        "bufferview",
    );
    let mut bad_buffer_range = document.clone();
    bad_buffer_range["buffers"][0]["byteLength"] = json!(10);
    assert_error_contains(
        &glb_from_document(&bad_buffer_range, Some(&bin), b' '),
        "exceeds buffer",
    );
    let mut bad_stride = document.clone();
    bad_stride["bufferViews"][0]["byteStride"] = json!(4);
    assert_error_contains(
        &glb_from_document(&bad_stride, Some(&bin), b' '),
        "bytestride",
    );
    let mut bad_stride_alignment = document.clone();
    bad_stride_alignment["bufferViews"][0]["byteStride"] = json!(6);
    assert_error_contains(
        &glb_from_document(&bad_stride_alignment, Some(&bin), b' '),
        "bytestride",
    );
    assert_error_contains(&glb_from_document(&document, None, b' '), "bin chunk");

    // Invalid base64 data URI.
    let bad_data_uri = json!({
        "asset": {"version": "2.0"},
        "buffers": [{
            "byteLength": 4,
            "uri": "data:application/octet-stream;base64,!!!!"
        }],
        "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 4}]
    });
    assert_error_contains(&glb_from_document(&bad_data_uri, None, b' '), "base64");

    // Deeply nested JSON is rejected by serde_json's recursion limit without
    // overflowing the stack.
    let deep_json = format!(
        "{{\"asset\":{{\"version\":\"2.0\"}},\"extras\":{}{}}}",
        "[".repeat(200),
        "]".repeat(200)
    );
    let mut deep_bytes = deep_json.into_bytes();
    pad4(&mut deep_bytes, b' ');
    let deep = glb_from_raw_json(&deep_bytes, None);
    assert!(parse_glb(&deep).is_err());
}

#[test]
fn records_unknown_chunks_after_json_and_after_bin_and_diffs_their_payloads() {
    let document = json!({
        "asset": {"version": "2.0"},
        "materials": [{"name": "Paint"}]
    });
    let mut json_padded = serde_json::to_vec(&document).expect("serialize");
    pad4(&mut json_padded, b' ');
    let unknown_type: u32 = 0x1234_5678;
    let unknown_payload = vec![1u8, 2, 3, 4];

    // Unknown chunk directly after JSON (no BIN chunk).
    let after_json = glb_from_chunks(&[
        (JSON_CHUNK_TYPE, json_padded.clone()),
        (unknown_type, unknown_payload.clone()),
    ]);
    let parsed = parse_glb(&after_json).expect("unknown chunk after JSON should be ignored");
    let chunks = parsed["container"]["chunks"]
        .as_array()
        .expect("chunk layout");
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0]["type"], "JSON");
    assert_eq!(chunks[0]["type_code"], "0x4e4f534a");
    assert_eq!(chunks[1]["type"], "UNKNOWN");
    assert_eq!(chunks[1]["type_code"], "0x12345678");
    assert_eq!(chunks[1]["ignored"], true);
    assert_eq!(chunks[1]["length"], 4);
    assert_eq!(chunks[1]["sha256"], hex_sha256(&unknown_payload));
    assert_eq!(chunks[1]["hashed_bytes"], 4);
    assert_eq!(chunks[1]["hash_truncated"], false);
    assert_eq!(parsed["container"]["bin_chunk"], Value::Null);

    // Unknown chunk after JSON + BIN (BIN stays the second chunk).
    let mut bin = sample_bin();
    pad4(&mut bin, 0);
    let after_bin = glb_from_chunks(&[
        (JSON_CHUNK_TYPE, json_padded.clone()),
        (BIN_CHUNK_TYPE, bin.clone()),
        (unknown_type, unknown_payload.clone()),
    ]);
    let parsed = parse_glb(&after_bin).expect("unknown chunk after BIN should be ignored");
    let chunks = parsed["container"]["chunks"]
        .as_array()
        .expect("chunk layout");
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0]["type"], "JSON");
    assert_eq!(chunks[1]["type"], "BIN");
    assert_eq!(chunks[2]["type"], "UNKNOWN");
    assert_eq!(chunks[2]["type_code"], "0x12345678");
    assert_eq!(chunks[2]["sha256"], hex_sha256(&unknown_payload));
    assert!(
        parsed["container"]["bin_chunk"]["sha256"]
            .as_str()
            .is_some()
    );

    // Changes inside an ignored unknown chunk still produce a diff.
    let other_payload = vec![1u8, 2, 3, 9];
    let changed = glb_from_chunks(&[
        (JSON_CHUNK_TYPE, json_padded.clone()),
        (BIN_CHUNK_TYPE, bin.clone()),
        (unknown_type, other_payload),
    ]);
    let left = parse_glb(&after_bin).expect("valid left GLB");
    let right = parse_glb(&changed).expect("valid right GLB");
    let diff = crate::diff::structured::compare_values("glb", &left, &right, 1_000);
    assert!(
        diff.changes
            .iter()
            .any(|change| change.path == "$.container.chunks[2].sha256"),
        "{:?}",
        diff.changes
    );
    assert!(
        !diff
            .changes
            .iter()
            .any(|change| change.path.starts_with("$.document")),
        "{:?}",
        diff.changes
    );

    // Unknown chunk type changes are also visible and deterministic.
    let retyped = glb_from_chunks(&[
        (JSON_CHUNK_TYPE, json_padded),
        (BIN_CHUNK_TYPE, bin),
        (0x8765_4321, vec![1, 2, 3, 4]),
    ]);
    let retyped = parse_glb(&retyped).expect("retyped unknown chunk GLB");
    let diff = crate::diff::structured::compare_values("glb", &left, &retyped, 1_000);
    assert!(
        diff.changes
            .iter()
            .any(|change| change.path == "$.container.chunks[2].type_code"),
        "{:?}",
        diff.changes
    );
}

#[test]
fn summarizes_node_cycles_and_invalid_children_without_recursion() {
    let document = json!({
        "asset": {"version": "2.0"},
        "nodes": [
            {"name": "A", "children": [1, 99]},
            {"name": "B", "children": [0]}
        ]
    });
    let value = parse_glb(&glb_from_document(&document, None, b' '))
        .expect("cyclic node hierarchy should still parse");
    let hierarchy = &value["summary"]["node_hierarchy"];
    assert_eq!(hierarchy["has_cycle"], true);
    assert_eq!(hierarchy["roots"], json!([]));
    assert_eq!(hierarchy["cycle_nodes"], json!([0]));
    assert_eq!(hierarchy["invalid_children"], json!([[0, 99]]));
}

#[test]
fn adversarial_glb_mutations_never_panic() {
    let document = sample_document("Paint");
    let bin = sample_bin();
    let seed = glb_from_document(&document, Some(&bin), b' ');
    malicious::assert_valid_parses("glb", &seed, parse_glb);

    let mut corpus = malicious::MalformedCorpus::new();
    corpus.add_truncations(&seed);
    corpus.add_byte_flips(&seed, &malicious::deterministic_offsets(seed.len()));
    corpus.add_trailing(&seed, &[0]);
    corpus.add_trailing(&seed, b"JUNK");
    malicious::assert_resilient("glb", &corpus.cases, parse_glb);
}
