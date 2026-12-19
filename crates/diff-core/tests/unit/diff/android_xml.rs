//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

fn push_u16(bytes: &mut Vec<u8>, value: u16) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn patch_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn xml_file(chunks: &[Vec<u8>]) -> Vec<u8> {
    let total = 8 + chunks.iter().map(Vec::len).sum::<usize>();
    let mut bytes = Vec::with_capacity(total);
    push_u16(&mut bytes, RES_XML_TYPE);
    push_u16(&mut bytes, 8);
    push_u32(&mut bytes, total as u32);
    for chunk in chunks {
        bytes.extend_from_slice(chunk);
    }
    bytes
}

fn encode_utf16_length(length: usize, out: &mut Vec<u8>) {
    if length > 0x7fff {
        push_u16(out, 0x8000 | ((length >> 16) as u16));
        push_u16(out, (length & 0xffff) as u16);
    } else {
        push_u16(out, length as u16);
    }
}

fn encode_utf8_length(length: usize, out: &mut Vec<u8>) {
    if length > 0x7f {
        out.push(0x80 | ((length >> 8) as u8));
        out.push((length & 0xff) as u8);
    } else {
        out.push(length as u8);
    }
}

fn string_pool(strings: &[&str], utf8: bool) -> Vec<u8> {
    let mut data = Vec::new();
    let mut offsets = Vec::new();
    for string in strings {
        offsets.push(data.len() as u32);
        if utf8 {
            encode_utf8_length(string.encode_utf16().count(), &mut data);
            encode_utf8_length(string.len(), &mut data);
            data.extend_from_slice(string.as_bytes());
            data.push(0);
        } else {
            let units: Vec<u16> = string.encode_utf16().collect();
            encode_utf16_length(units.len(), &mut data);
            for unit in units {
                push_u16(&mut data, unit);
            }
            push_u16(&mut data, 0);
        }
    }
    while data.len() % 4 != 0 {
        data.push(0);
    }
    let header_size = 28usize;
    let strings_start = header_size + offsets.len() * 4;
    let total = strings_start + data.len();
    let mut chunk = Vec::with_capacity(total);
    push_u16(&mut chunk, RES_STRING_POOL_TYPE);
    push_u16(&mut chunk, header_size as u16);
    push_u32(&mut chunk, total as u32);
    push_u32(&mut chunk, strings.len() as u32);
    push_u32(&mut chunk, 0);
    push_u32(&mut chunk, if utf8 { 0x100 } else { 0 });
    push_u32(&mut chunk, strings_start as u32);
    push_u32(&mut chunk, 0);
    for offset in offsets {
        push_u32(&mut chunk, offset);
    }
    chunk.extend_from_slice(&data);
    chunk
}

fn raw_chunk(chunk_type: u16, body: &[u8]) -> Vec<u8> {
    let total = 8 + body.len();
    let mut chunk = Vec::with_capacity(total);
    push_u16(&mut chunk, chunk_type);
    push_u16(&mut chunk, 8);
    push_u32(&mut chunk, total as u32);
    chunk.extend_from_slice(body);
    chunk
}

fn resource_map(ids: &[u32]) -> Vec<u8> {
    let mut body = Vec::with_capacity(ids.len() * 4);
    for id in ids {
        push_u32(&mut body, *id);
    }
    raw_chunk(RES_XML_RESOURCE_MAP_TYPE, &body)
}

fn namespace_chunk(chunk_type: u16, prefix_index: u32, uri_index: u32) -> Vec<u8> {
    let mut chunk = Vec::with_capacity(24);
    push_u16(&mut chunk, chunk_type);
    push_u16(&mut chunk, XML_NODE_HEADER_SIZE as u16);
    push_u32(&mut chunk, 24);
    push_u32(&mut chunk, 1);
    push_u32(&mut chunk, NO_INDEX);
    push_u32(&mut chunk, prefix_index);
    push_u32(&mut chunk, uri_index);
    chunk
}

struct Attribute {
    namespace: u32,
    name: u32,
    raw_value: u32,
    data_type: u8,
    data: u32,
}

impl Attribute {
    fn typed(namespace: u32, name: u32, data_type: u8, data: u32) -> Self {
        Self {
            namespace,
            name,
            raw_value: NO_INDEX,
            data_type,
            data,
        }
    }

    fn string(namespace: u32, name: u32, raw_value: u32) -> Self {
        Self {
            namespace,
            name,
            raw_value,
            data_type: 0x03,
            data: raw_value,
        }
    }
}

fn start_element(namespace: u32, name: u32, attributes: &[Attribute]) -> Vec<u8> {
    let total = 16 + 20 + attributes.len() * 20;
    let mut chunk = Vec::with_capacity(total);
    push_u16(&mut chunk, RES_XML_START_ELEMENT_TYPE);
    push_u16(&mut chunk, XML_NODE_HEADER_SIZE as u16);
    push_u32(&mut chunk, total as u32);
    push_u32(&mut chunk, 1);
    push_u32(&mut chunk, NO_INDEX);
    push_u32(&mut chunk, namespace);
    push_u32(&mut chunk, name);
    push_u16(&mut chunk, 20);
    push_u16(&mut chunk, 20);
    push_u16(&mut chunk, attributes.len() as u16);
    push_u16(&mut chunk, 0);
    push_u16(&mut chunk, 0);
    push_u16(&mut chunk, 0);
    for attribute in attributes {
        push_u32(&mut chunk, attribute.namespace);
        push_u32(&mut chunk, attribute.name);
        push_u32(&mut chunk, attribute.raw_value);
        push_u16(&mut chunk, 8);
        chunk.push(0);
        chunk.push(attribute.data_type);
        push_u32(&mut chunk, attribute.data);
    }
    chunk
}

fn end_element(namespace: u32, name: u32) -> Vec<u8> {
    let mut chunk = Vec::with_capacity(24);
    push_u16(&mut chunk, RES_XML_END_ELEMENT_TYPE);
    push_u16(&mut chunk, XML_NODE_HEADER_SIZE as u16);
    push_u32(&mut chunk, 24);
    push_u32(&mut chunk, 1);
    push_u32(&mut chunk, NO_INDEX);
    push_u32(&mut chunk, namespace);
    push_u32(&mut chunk, name);
    chunk
}

#[test]
fn parses_manifest_attributes_and_tree() {
    let bytes = std::fs::read(fixture("apk/manifest1.axml")).unwrap();
    let value = parse_android_xml(&bytes).unwrap();
    assert_eq!(value["format"], "android-xml");
    assert_eq!(
        value["namespaces"]["android"],
        "http://schemas.android.com/apk/res/android"
    );
    assert_eq!(value["root"]["name"], "manifest");
    assert_eq!(value["root"]["attributes"]["android:versionCode"], "1");
    assert_eq!(value["root"]["attributes"]["package"], "com.any.any");
    assert_eq!(value["root"]["children"][0]["name"], "uses-permission");
}

#[test]
fn rejects_truncated_manifest() {
    let bytes = std::fs::read(fixture("apk/manifest1.axml")).unwrap();
    assert!(parse_android_xml(&bytes[..16]).is_err());
}

#[test]
fn parses_utf8_and_utf16_string_pools() {
    let long = "l".repeat(200);
    let emoji = "héllo 😀";
    for utf8 in [false, true] {
        let strings = ["manifest", "label", "long", emoji, long.as_str()];
        let chunks = vec![
            string_pool(&strings, utf8),
            start_element(
                NO_INDEX,
                0,
                &[
                    Attribute::string(NO_INDEX, 1, 3),
                    Attribute::string(NO_INDEX, 2, 4),
                ],
            ),
            end_element(NO_INDEX, 0),
        ];
        let value = parse_android_xml(&xml_file(&chunks)).unwrap();
        assert_eq!(value["root"]["attributes"]["label"], emoji);
        assert_eq!(value["root"]["attributes"]["long"], long);
    }
}

#[test]
fn decodes_typed_values_deterministically() {
    let strings = [
        "manifest",
        "dec",
        "hex",
        "dip",
        "scaledSp",
        "half",
        "quarterParent",
        "color",
        "flag",
        "float",
        "reference",
        "attr",
        "dynamic",
        "typedString",
        "text",
    ];
    let complex = |mantissa: u32, radix: u32, unit: u32| -> u32 {
        ((mantissa & 0x00ff_ffff) << 8) | (radix << 4) | unit
    };
    let chunks = vec![
        string_pool(&strings, false),
        start_element(
            NO_INDEX,
            0,
            &[
                Attribute::typed(NO_INDEX, 1, 0x10, (-42i32) as u32),
                Attribute::typed(NO_INDEX, 2, 0x11, 0x1234),
                Attribute::typed(NO_INDEX, 3, 0x05, complex(16, 0, 1)),
                Attribute::typed(NO_INDEX, 4, 0x05, complex(1600, 1, 2)),
                Attribute::typed(NO_INDEX, 5, 0x06, complex(0x40_0000, 3, 0)),
                Attribute::typed(NO_INDEX, 6, 0x06, complex(0x20_0000, 3, 1)),
                Attribute::typed(NO_INDEX, 7, 0x1c, 0xff11_2233),
                Attribute::typed(NO_INDEX, 8, 0x12, u32::MAX),
                Attribute::typed(NO_INDEX, 9, 0x04, 1.5f32.to_bits()),
                Attribute::typed(NO_INDEX, 10, 0x01, 0x7f01_0000),
                Attribute::typed(NO_INDEX, 11, 0x02, 0x0101_0000),
                Attribute::typed(NO_INDEX, 12, 0x07, 0x0102_0000),
                Attribute::typed(NO_INDEX, 13, 0x03, 14),
            ],
        ),
        end_element(NO_INDEX, 0),
    ];
    let value = parse_android_xml(&xml_file(&chunks)).unwrap();
    let attrs = &value["root"]["attributes"];
    assert_eq!(attrs["dec"], "-42");
    assert_eq!(attrs["hex"], "0x1234");
    assert_eq!(attrs["dip"], "16dip");
    assert_eq!(attrs["scaledSp"], "12.5sp");
    assert_eq!(attrs["half"], "50%");
    assert_eq!(attrs["quarterParent"], "25%p");
    assert_eq!(attrs["color"], "#ff112233");
    assert_eq!(attrs["flag"], "true");
    assert_eq!(attrs["float"], "1.5");
    assert_eq!(attrs["reference"], "@0x7f010000");
    assert_eq!(attrs["attr"], "?0x01010000");
    assert_eq!(attrs["dynamic"], "@dynamic/0x01020000");
    assert_eq!(attrs["typedString"], "text");
}

#[test]
fn handles_namespace_scopes_resource_map_and_end_elements() {
    let strings = [
        "manifest",
        "p",
        "urn:outer",
        "x",
        "urn:inner",
        "y",
        "child",
        "versionCode",
        "android",
        "http://schemas.android.com/apk/res/android",
        "",
        "z",
        "urn:missing",
    ];
    let mut ids = vec![0u32; 11];
    ids[10] = 0x0101_0999;
    let chunks = vec![
        string_pool(&strings, true),
        resource_map(&ids),
        namespace_chunk(RES_XML_START_NAMESPACE_TYPE, 8, 9),
        namespace_chunk(RES_XML_START_NAMESPACE_TYPE, 1, 2),
        start_element(
            NO_INDEX,
            0,
            &[
                Attribute::typed(9, 7, 0x10, 1),
                Attribute::typed(2, 3, 0x10, 2),
                Attribute::typed(NO_INDEX, 10, 0x10, 3),
                Attribute::typed(12, 11, 0x10, 4),
            ],
        ),
        namespace_chunk(RES_XML_START_NAMESPACE_TYPE, 1, 4),
        start_element(NO_INDEX, 6, &[Attribute::typed(4, 5, 0x10, 5)]),
        end_element(NO_INDEX, 6),
        namespace_chunk(RES_XML_END_NAMESPACE_TYPE, 1, 4),
        start_element(NO_INDEX, 6, &[Attribute::typed(2, 3, 0x10, 6)]),
        end_element(NO_INDEX, 6),
        end_element(NO_INDEX, 0),
        namespace_chunk(RES_XML_END_NAMESPACE_TYPE, 1, 2),
        namespace_chunk(RES_XML_END_NAMESPACE_TYPE, 8, 9),
    ];
    let value = parse_android_xml(&xml_file(&chunks)).unwrap();
    assert_eq!(
        value["namespaces"]["android"],
        "http://schemas.android.com/apk/res/android"
    );
    assert_eq!(value["namespaces"]["p"], "urn:inner");
    let attrs = &value["root"]["attributes"];
    assert_eq!(attrs["android:versionCode"], "1");
    assert_eq!(attrs["p:x"], "2");
    assert_eq!(attrs["@0x01010999"], "3");
    assert_eq!(attrs["{urn:missing}z"], "4");
    assert_eq!(value["root"]["children"][0]["attributes"]["p:y"], "5");
    assert_eq!(value["root"]["children"][1]["attributes"]["p:x"], "6");
}

#[test]
fn ignores_unknown_chunks() {
    let strings = ["manifest"];
    let chunks = vec![
        string_pool(&strings, true),
        raw_chunk(0x0179, &[1, 2, 3, 4]),
        start_element(NO_INDEX, 0, &[]),
        end_element(NO_INDEX, 0),
    ];
    let value = parse_android_xml(&xml_file(&chunks)).unwrap();
    assert_eq!(value["root"]["name"], "manifest");
}

#[test]
fn rejects_malformed_chunks_and_unsafe_bounds() {
    let strings = ["manifest"];
    let mut huge_pool = Vec::new();
    push_u16(&mut huge_pool, RES_STRING_POOL_TYPE);
    push_u16(&mut huge_pool, 28);
    push_u32(&mut huge_pool, 28);
    push_u32(&mut huge_pool, u32::MAX);
    push_u32(&mut huge_pool, 0);
    push_u32(&mut huge_pool, 0);
    push_u32(&mut huge_pool, 28);
    push_u32(&mut huge_pool, 0);
    assert!(parse_android_xml(&xml_file(&[huge_pool])).is_err());

    let mut bad_header = string_pool(&strings, true);
    bad_header[2..4].copy_from_slice(&4u16.to_le_bytes());
    assert!(parse_android_xml(&xml_file(&[bad_header])).is_err());

    let mut bad_offset = string_pool(&strings, false);
    patch_u32(&mut bad_offset, 28, 0xffff_ff00);
    assert!(parse_android_xml(&xml_file(&[bad_offset])).is_err());

    let mut valid = xml_file(&[
        string_pool(&strings, true),
        start_element(NO_INDEX, 0, &[]),
        end_element(NO_INDEX, 0),
    ]);
    assert!(parse_android_xml(&valid).is_ok());
    let padded_size = (valid.len() + 4) as u32;
    patch_u32(&mut valid, 4, padded_size);
    valid.extend_from_slice(&[0, 0, 0, 0]);
    assert!(parse_android_xml(&valid).is_err());

    let mismatched = vec![
        string_pool(&["manifest", "other"], true),
        start_element(NO_INDEX, 0, &[]),
        end_element(NO_INDEX, 1),
    ];
    assert!(parse_android_xml(&xml_file(&mismatched)).is_err());

    let unbalanced_namespace = vec![
        string_pool(&strings, true),
        namespace_chunk(RES_XML_END_NAMESPACE_TYPE, 0, 0),
    ];
    assert!(parse_android_xml(&xml_file(&unbalanced_namespace)).is_err());

    let mut bad_attribute = start_element(NO_INDEX, 0, &[Attribute::typed(NO_INDEX, 0, 0x10, 1)]);
    bad_attribute[48..50].copy_from_slice(&4u16.to_le_bytes());
    let bad_attribute_chunks = vec![
        string_pool(&strings, true),
        bad_attribute,
        end_element(NO_INDEX, 0),
    ];
    assert!(parse_android_xml(&xml_file(&bad_attribute_chunks)).is_err());

    let mut nested = vec![string_pool(&strings, true)];
    for _ in 0..=MAX_XML_DEPTH {
        nested.push(start_element(NO_INDEX, 0, &[]));
    }
    for _ in 0..=MAX_XML_DEPTH {
        nested.push(end_element(NO_INDEX, 0));
    }
    assert!(parse_android_xml(&xml_file(&nested)).is_err());
}
