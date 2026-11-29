//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn parses_cbor_map_array_and_bytes() {
    let bytes = [
        0xa3, 0x61, b'a', 0x01, 0x61, b'b', 0x82, 0xf5, 0x61, b'x', 0x61, b'c', 0x43, 0x00, 0x01,
        0x02,
    ];
    let value = parse_cbor(&bytes).unwrap();
    assert_eq!(value["a"], 1);
    assert_eq!(value["b"][0], true);
    assert_eq!(value["b"][1], "x");
    assert_eq!(value["c"]["$bytes"], "AAEC");
}

#[test]
fn parses_messagepack_map_and_binary() {
    let bytes = [
        0x82, 0xa1, b'a', 0x01, 0xa1, b'b', 0xc4, 0x03, 0x00, 0x01, 0x02,
    ];
    let value = parse_messagepack(&bytes).unwrap();
    assert_eq!(value["a"], 1);
    assert_eq!(value["b"]["$bytes"], "AAEC");
}

#[test]
fn top_level_sequences_are_not_arrays() {
    // One array containing 1,2 vs two top-level values 1,2.
    let cbor_array = parse_cbor(&[0x82, 0x01, 0x02]).unwrap();
    let cbor_sequence = parse_cbor(&[0x01, 0x02]).unwrap();
    assert_ne!(cbor_array, cbor_sequence);
    assert!(cbor_sequence.get("$sequence").is_some());

    let msgpack_array = parse_messagepack(&[0x92, 0x01, 0x02]).unwrap();
    let msgpack_sequence = parse_messagepack(&[0x01, 0x02]).unwrap();
    assert_ne!(msgpack_array, msgpack_sequence);
    assert!(msgpack_sequence.get("$sequence").is_some());
}

#[test]
fn rejects_deeply_nested_serialization_payloads() {
    let mut cbor = vec![0x81; 2_000];
    cbor.push(0x00);
    assert!(parse_cbor(&cbor).is_err());

    let mut msgpack = vec![0x91; 2_000];
    msgpack.push(0x00);
    assert!(parse_messagepack(&msgpack).is_err());

    let protobuf = vec![0x0b; 2_000];
    assert!(parse_protobuf(&protobuf).is_err());
}

#[test]
fn parses_protobuf_scalars_and_nested_messages() {
    let bytes = [
        0x08, 0x96, 0x01, 0x12, 0x02, b'h', b'i', 0x1a, 0x04, 0x08, 0x01, 0x10, 0x02,
    ];
    let value = parse_protobuf(&bytes).unwrap();
    assert_eq!(value["field_1"], 150);
    assert_eq!(value["field_2"], "hi");
    assert_eq!(value["field_3"]["field_1"], 1);
    assert_eq!(value["field_3"]["field_2"], 2);
}
