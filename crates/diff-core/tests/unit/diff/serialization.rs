//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use crate::diff::structured::compare_values;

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
fn rejects_declared_lengths_beyond_remaining_input() {
    let mut cbor = vec![0x9b];
    cbor.extend_from_slice(&u64::MAX.to_be_bytes());
    let error = parse_cbor(&cbor).unwrap_err();
    assert!(
        error.contains("array length exceeds remaining input"),
        "{error}"
    );

    let mut msgpack = vec![0xdd];
    msgpack.extend_from_slice(&u32::MAX.to_be_bytes());
    let error = parse_messagepack(&msgpack).unwrap_err();
    assert!(
        error.contains("array length exceeds remaining input"),
        "{error}"
    );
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

#[test]
fn preserves_non_finite_floats_in_cbor_and_messagepack() {
    let mut cbor = vec![0x88];
    cbor.extend_from_slice(&[0xf9, 0x7e, 0x00]); // half NaN
    cbor.extend_from_slice(&[0xf9, 0x7c, 0x00]); // half +inf
    cbor.extend_from_slice(&[0xf9, 0xfc, 0x00]); // half -inf
    cbor.extend_from_slice(&[0xf9, 0x3e, 0x00]); // half 1.5
    cbor.extend_from_slice(&[0xfa, 0x7f, 0xc0, 0x00, 0x00]); // f32 NaN
    cbor.extend_from_slice(&[0xfa, 0xff, 0x80, 0x00, 0x00]); // f32 -inf
    cbor.extend_from_slice(&[0xfb, 0x7f, 0xf0, 0, 0, 0, 0, 0, 0]); // f64 +inf
    cbor.extend_from_slice(&[0xfb, 0x7f, 0xf8, 0, 0, 0, 0, 0, 0]); // f64 NaN
    assert_eq!(
        parse_cbor(&cbor).unwrap(),
        json!([
            {"$float": "nan"},
            {"$float": "inf"},
            {"$float": "-inf"},
            1.5,
            {"$float": "nan"},
            {"$float": "-inf"},
            {"$float": "inf"},
            {"$float": "nan"},
        ])
    );

    let mut msgpack = vec![0x98];
    msgpack.extend_from_slice(&[0xca, 0x7f, 0xc0, 0x00, 0x00]); // f32 NaN
    msgpack.extend_from_slice(&[0xca, 0x7f, 0x80, 0x00, 0x00]); // f32 +inf
    msgpack.extend_from_slice(&[0xca, 0xff, 0x80, 0x00, 0x00]); // f32 -inf
    msgpack.extend_from_slice(&[0xca, 0x3f, 0xc0, 0x00, 0x00]); // f32 1.5
    msgpack.extend_from_slice(&[0xcb, 0x7f, 0xf8, 0, 0, 0, 0, 0, 0]); // f64 NaN
    msgpack.extend_from_slice(&[0xcb, 0x7f, 0xf0, 0, 0, 0, 0, 0, 0]); // f64 +inf
    msgpack.extend_from_slice(&[0xcb, 0xff, 0xf0, 0, 0, 0, 0, 0, 0]); // f64 -inf
    msgpack.extend_from_slice(&[0xcb, 0x40, 0, 0, 0, 0, 0, 0, 0]); // f64 2.0
    assert_eq!(
        parse_messagepack(&msgpack).unwrap(),
        json!([
            {"$float": "nan"},
            {"$float": "inf"},
            {"$float": "-inf"},
            1.5,
            {"$float": "nan"},
            {"$float": "inf"},
            {"$float": "-inf"},
            2.0,
        ])
    );
}

#[test]
fn preserves_colliding_map_keys_and_is_order_independent() {
    let cbor_a = [
        0xa4, 0x61, b'1', 0x64, b't', b'e', b'x', b't', 0x01, 0x63, b'i', b'n', b't', 0x64, b't',
        b'r', b'u', b'e', 0x69, b't', b'e', b'x', b't', b'-', b'b', b'o', b'o', b'l', 0xf5, 0x64,
        b'b', b'o', b'o', b'l',
    ];
    let cbor_b = [
        0xa4, 0x01, 0x63, b'i', b'n', b't', 0x61, b'1', 0x64, b't', b'e', b'x', b't', 0xf5, 0x64,
        b'b', b'o', b'o', b'l', 0x64, b't', b'r', b'u', b'e', 0x69, b't', b'e', b'x', b't', b'-',
        b'b', b'o', b'o', b'l',
    ];
    let cbor_left = parse_cbor(&cbor_a).unwrap();
    let cbor_right = parse_cbor(&cbor_b).unwrap();
    assert_eq!(
        cbor_left,
        json!({
            "1": "text",
            "$key:1": "int",
            "true": "text-bool",
            "$key:true": "bool",
        })
    );
    assert_eq!(cbor_left, cbor_right);
    assert!(
        compare_values("cbor", &cbor_left, &cbor_right, 100)
            .changes
            .is_empty()
    );
    assert_eq!(
        parse_cbor(&[0xa1, 0x01, 0x63, b'o', b'n', b'e']).unwrap(),
        json!({"1": "one"})
    );

    let msgpack_a = [
        0x84, 0xa1, b'1', 0xa4, b't', b'e', b'x', b't', 0x01, 0xa3, b'i', b'n', b't', 0xa4, b't',
        b'r', b'u', b'e', 0xa9, b't', b'e', b'x', b't', b'-', b'b', b'o', b'o', b'l', 0xc3, 0xa4,
        b'b', b'o', b'o', b'l',
    ];
    let msgpack_b = [
        0x84, 0x01, 0xa3, b'i', b'n', b't', 0xa1, b'1', 0xa4, b't', b'e', b'x', b't', 0xc3, 0xa4,
        b'b', b'o', b'o', b'l', 0xa4, b't', b'r', b'u', b'e', 0xa9, b't', b'e', b'x', b't', b'-',
        b'b', b'o', b'o', b'l',
    ];
    let msgpack_left = parse_messagepack(&msgpack_a).unwrap();
    let msgpack_right = parse_messagepack(&msgpack_b).unwrap();
    assert_eq!(
        msgpack_left,
        json!({
            "1": "text",
            "$key:1": "int",
            "true": "text-bool",
            "$key:true": "bool",
        })
    );
    assert_eq!(msgpack_left, msgpack_right);
    assert!(
        compare_values("messagepack", &msgpack_left, &msgpack_right, 100)
            .changes
            .is_empty()
    );
    assert_eq!(
        parse_messagepack(&[0x81, 0x01, 0xa3, b'o', b'n', b'e']).unwrap(),
        json!({"1": "one"})
    );
}

#[test]
fn protobuf_rejects_invalid_varints_and_field_numbers() {
    let field_one_key = [0x08];
    let mut max_value = field_one_key.to_vec();
    max_value.extend_from_slice(&[0xff; 9]);
    max_value.push(0x01);
    let value = parse_protobuf(&max_value).unwrap();
    assert_eq!(value["field_1"], Value::from(u64::MAX));

    let mut overflowing = field_one_key.to_vec();
    overflowing.extend_from_slice(&[0x80; 9]);
    overflowing.push(0x02);
    assert!(
        parse_protobuf(&overflowing)
            .unwrap_err()
            .contains("overflow")
    );

    let mut too_long = field_one_key.to_vec();
    too_long.extend_from_slice(&[0x80; 10]);
    assert!(parse_protobuf(&too_long).unwrap_err().contains("too long"));
    assert!(parse_protobuf(&[0x08, 0x80]).is_err());

    let max_field = (1u64 << 29) - 1;
    let mut max_field_key = Vec::new();
    push_proto_varint(&mut max_field_key, max_field << 3);
    max_field_key.push(0x01);
    let value = parse_protobuf(&max_field_key).unwrap();
    let field_name = format!("field_{max_field}");
    assert_eq!(value[field_name.as_str()], 1);

    let invalid_field = 1u64 << 29;
    let mut invalid_field_key = Vec::new();
    push_proto_varint(&mut invalid_field_key, invalid_field << 3);
    assert!(
        parse_protobuf(&invalid_field_key)
            .unwrap_err()
            .contains("exceeds")
    );
}

fn push_proto_varint(output: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        output.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    output.push(value as u8);
}
