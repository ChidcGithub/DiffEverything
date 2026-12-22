//! Unit tests for the DICOM parser with synthesized Part 10 and raw files.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use serde_json::json;
use sha2::{Digest, Sha256};

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn put_u16(out: &mut Vec<u8>, value: u16, endian: Endian) {
    match endian {
        Endian::Little => out.extend_from_slice(&value.to_le_bytes()),
        Endian::Big => out.extend_from_slice(&value.to_be_bytes()),
    }
}

fn put_u32(out: &mut Vec<u8>, value: u32, endian: Endian) {
    match endian {
        Endian::Little => out.extend_from_slice(&value.to_le_bytes()),
        Endian::Big => out.extend_from_slice(&value.to_be_bytes()),
    }
}

fn explicit_element(group: u16, element: u16, vr: &str, value: &[u8], endian: Endian) -> Vec<u8> {
    let mut out = Vec::new();
    put_u16(&mut out, group, endian);
    put_u16(&mut out, element, endian);
    out.extend_from_slice(vr.as_bytes());
    if needs_long_length(vr) {
        out.extend_from_slice(&[0, 0]);
        put_u32(&mut out, value.len() as u32, endian);
    } else {
        put_u16(&mut out, value.len() as u16, endian);
    }
    out.extend_from_slice(value);
    out
}

fn explicit_undefined_element(
    group: u16,
    element: u16,
    vr: &str,
    value: &[u8],
    endian: Endian,
) -> Vec<u8> {
    let mut out = Vec::new();
    put_u16(&mut out, group, endian);
    put_u16(&mut out, element, endian);
    out.extend_from_slice(vr.as_bytes());
    if needs_long_length(vr) {
        out.extend_from_slice(&[0, 0]);
    }
    put_u32(&mut out, UNDEFINED_LEN, endian);
    out.extend_from_slice(value);
    out
}

fn implicit_element(group: u16, element: u16, value: &[u8], endian: Endian) -> Vec<u8> {
    let mut out = Vec::new();
    put_u16(&mut out, group, endian);
    put_u16(&mut out, element, endian);
    put_u32(&mut out, value.len() as u32, endian);
    out.extend_from_slice(value);
    out
}

fn item_tag(element: u16, length: u32, endian: Endian) -> Vec<u8> {
    let mut out = Vec::new();
    put_u16(&mut out, 0xFFFE, endian);
    put_u16(&mut out, element, endian);
    put_u32(&mut out, length, endian);
    out
}

fn us(value: u16, endian: Endian) -> Vec<u8> {
    let mut out = Vec::new();
    put_u16(&mut out, value, endian);
    out
}

fn sample_dataset(explicit: bool, endian: Endian, patient_name: &str, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let add =
        |group: u16, element: u16, vr: &str, value: &[u8], endian: Endian, out: &mut Vec<u8>| {
            if explicit {
                out.extend_from_slice(&explicit_element(group, element, vr, value, endian));
            } else {
                out.extend_from_slice(&implicit_element(group, element, value, endian));
            }
        };
    add(
        0x0008,
        0x0016,
        "UI",
        b"1.2.840.10008.5.1.4.1.1.2\0",
        endian,
        &mut out,
    );
    add(
        0x0008,
        0x0018,
        "UI",
        b"1.2.826.0.1.3680043.8.498.1\0",
        endian,
        &mut out,
    );
    add(0x0008, 0x0060, "CS", b"CT", endian, &mut out);
    add(
        0x0010,
        0x0010,
        "PN",
        patient_name.as_bytes(),
        endian,
        &mut out,
    );
    add(0x0010, 0x0020, "LO", b"12345", endian, &mut out);
    add(0x0010, 0x0030, "DA", b"19700101", endian, &mut out);
    add(0x0010, 0x0040, "CS", b"M", endian, &mut out);
    add(0x0008, 0x0070, "LO", b"Acme", endian, &mut out);
    add(0x0008, 0x1090, "LO", b"Model X", endian, &mut out);
    add(0x0020, 0x000D, "UI", b"1.2.3.4\0", endian, &mut out);
    add(0x0020, 0x000E, "UI", b"1.2.3.4.5\0", endian, &mut out);
    add(0x0008, 0x0020, "DA", b"20240101", endian, &mut out);
    add(0x0008, 0x0030, "TM", b"120000", endian, &mut out);
    add(0x0008, 0x1030, "LO", b"Study", endian, &mut out);
    add(0x0008, 0x103E, "LO", b"Series", endian, &mut out);
    add(0x0020, 0x0013, "IS", b"7", endian, &mut out);
    add(0x0028, 0x0002, "US", &us(1, endian), endian, &mut out);
    add(0x0028, 0x0004, "CS", b"MONOCHROME2", endian, &mut out);
    add(0x0028, 0x0010, "US", &us(2, endian), endian, &mut out);
    add(0x0028, 0x0011, "US", &us(2, endian), endian, &mut out);
    add(0x0028, 0x0100, "US", &us(8, endian), endian, &mut out);
    add(0x0028, 0x0101, "US", &us(8, endian), endian, &mut out);
    add(0x0028, 0x0102, "US", &us(7, endian), endian, &mut out);
    add(0x0028, 0x0103, "US", &us(0, endian), endian, &mut out);
    add(0x0018, 0x0050, "DS", b"1.5", endian, &mut out);
    add(0x0018, 0x0088, "DS", b"2.0", endian, &mut out);
    add(0x0028, 0x0030, "DS", b"0.5\\0.5", endian, &mut out);
    add(0x0020, 0x0032, "DS", b"1\\2\\3", endian, &mut out);
    add(0x0020, 0x0037, "DS", b"1\\0\\0\\0\\1\\0", endian, &mut out);
    add(0x7FE0, 0x0010, "OW", pixels, endian, &mut out);
    out
}

fn part10(transfer_syntax: &str, dataset: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 128];
    out.extend_from_slice(b"DICM");
    out.extend_from_slice(&explicit_element(
        0x0002,
        0x0002,
        "UI",
        b"1.2.840.10008.5.1.4.1.1.2\0",
        Endian::Little,
    ));
    out.extend_from_slice(&explicit_element(
        0x0002,
        0x0003,
        "UI",
        b"1.2.826.0.1.3680043.8.498.1\0",
        Endian::Little,
    ));
    let ts = format!("{transfer_syntax}\0");
    out.extend_from_slice(&explicit_element(
        0x0002,
        0x0010,
        "UI",
        ts.as_bytes(),
        Endian::Little,
    ));
    out.extend_from_slice(dataset);
    out
}

#[test]
fn parses_part10_explicit_little_endian_and_pixel_stats() {
    let pixels = [0u8, 1, 2, 3];
    let dataset = sample_dataset(true, Endian::Little, "Doe^John", &pixels);
    let bytes = part10("1.2.840.10008.1.2.1", &dataset);
    let value = parse_dicom(&bytes).expect("valid DICOM");
    assert_eq!(value["format"], "dicom");
    assert_eq!(value["part10"], true);
    assert_eq!(value["explicit_vr"], true);
    assert_eq!(value["endianness"], "little");
    assert_eq!(value["transfer_syntax_uid"], "1.2.840.10008.1.2.1");
    assert_eq!(value["transfer_syntax_name"], "Explicit VR Little Endian");
    let meta = &value["metadata"];
    assert_eq!(meta["patient_name"], "Doe^John");
    assert_eq!(meta["patient_id"], "12345");
    assert_eq!(meta["patient_birth_date"], "19700101");
    assert_eq!(meta["patient_sex"], "M");
    assert_eq!(meta["study_instance_uid"], "1.2.3.4");
    assert_eq!(meta["series_instance_uid"], "1.2.3.4.5");
    assert_eq!(meta["study_date"], "20240101");
    assert_eq!(meta["study_time"], "120000");
    assert_eq!(meta["study_description"], "Study");
    assert_eq!(meta["series_description"], "Series");
    assert_eq!(meta["modality"], "CT");
    assert_eq!(meta["manufacturer"], "Acme");
    assert_eq!(meta["manufacturer_model"], "Model X");
    assert_eq!(meta["instance_number"], 7);
    assert_eq!(meta["rows"], 2);
    assert_eq!(meta["columns"], 2);
    assert_eq!(meta["bits_allocated"], 8);
    assert_eq!(meta["bits_stored"], 8);
    assert_eq!(meta["high_bit"], 7);
    assert_eq!(meta["pixel_representation"], 0);
    assert_eq!(meta["samples_per_pixel"], 1);
    assert_eq!(meta["photometric_interpretation"], "MONOCHROME2");
    assert_eq!(meta["slice_thickness"], 1.5);
    assert_eq!(meta["spacing_between_slices"], 2.0);
    assert_eq!(meta["pixel_spacing"], json!([0.5, 0.5]));
    assert_eq!(meta["image_position"], json!([1.0, 2.0, 3.0]));
    assert_eq!(
        meta["image_orientation"],
        json!([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    );
    assert_eq!(meta["sop_class_uid"], "1.2.840.10008.5.1.4.1.1.2");
    assert_eq!(meta["sop_instance_uid"], "1.2.826.0.1.3680043.8.498.1");

    let pixel = &value["pixel_data"];
    assert_eq!(pixel["length"], 4);
    assert_eq!(pixel["sha256"], sha256_hex(&pixels));
    assert_eq!(pixel["encapsulated"], false);
    assert_eq!(pixel["scalar_type"], "U8");
    assert_eq!(pixel["stats"]["elements"], 4);
    assert_eq!(pixel["stats"]["min"], 0.0);
    assert_eq!(pixel["stats"]["max"], 3.0);
    assert_eq!(pixel["stats"]["mean"], 1.5);
    assert_eq!(pixel["histogram"]["bins"], 256);
    assert_eq!(pixel["histogram"]["kind"], "u8_exact");
    assert_eq!(pixel["histogram"]["sampled"], false);
    let counts = pixel["histogram"]["counts"].as_array().expect("counts");
    assert_eq!(counts[0], 1);
    assert_eq!(counts[1], 1);
    assert_eq!(counts[2], 1);
    assert_eq!(counts[3], 1);
    assert_eq!(counts.iter().filter_map(Value::as_u64).sum::<u64>(), 4);

    assert!(value["elements"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["tag"] == "0010,0010" && item["value"] == "Doe^John")
    }));
    assert!(
        value["meta_elements"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["tag"] == "0002,0010"))
    );
    assert_eq!(value["elements_truncated"], false);
    assert!(value["tag_count"].as_u64().unwrap_or(0) > 20);
    assert_eq!(value["tag_sha256"].as_str().map(str::len), Some(64));

    let serialized = serde_json::to_string(&value).expect("serialize");
    let second = parse_dicom(&bytes).expect("deterministic");
    assert_eq!(
        serialized,
        serde_json::to_string(&second).expect("serialize second")
    );
}

#[test]
fn parses_explicit_big_endian_and_16_bit_pixel_summary() {
    let mut pixels = Vec::new();
    for value in [256u16, 512, 768, 1024] {
        pixels.extend_from_slice(&value.to_be_bytes());
    }
    let mut dataset = Vec::new();
    dataset.extend_from_slice(&explicit_element(
        0x0028,
        0x0010,
        "US",
        &us(2, Endian::Big),
        Endian::Big,
    ));
    dataset.extend_from_slice(&explicit_element(
        0x0028,
        0x0011,
        "US",
        &us(2, Endian::Big),
        Endian::Big,
    ));
    dataset.extend_from_slice(&explicit_element(
        0x0028,
        0x0100,
        "US",
        &us(16, Endian::Big),
        Endian::Big,
    ));
    dataset.extend_from_slice(&explicit_element(
        0x0028,
        0x0103,
        "US",
        &us(0, Endian::Big),
        Endian::Big,
    ));
    dataset.extend_from_slice(&explicit_element(
        0x0010,
        0x0010,
        "PN",
        b"Big^Endian",
        Endian::Big,
    ));
    dataset.extend_from_slice(&explicit_element(
        0x7FE0,
        0x0010,
        "OW",
        &pixels,
        Endian::Big,
    ));
    let bytes = part10("1.2.840.10008.1.2.2", &dataset);
    let value = parse_dicom(&bytes).expect("big endian DICOM");
    assert_eq!(value["endianness"], "big");
    assert_eq!(value["explicit_vr"], true);
    assert_eq!(value["metadata"]["rows"], 2);
    assert_eq!(value["metadata"]["columns"], 2);
    assert_eq!(value["metadata"]["patient_name"], "Big^Endian");
    let pixel = &value["pixel_data"];
    assert_eq!(pixel["length"], 8);
    assert_eq!(pixel["sha256"], sha256_hex(&pixels));
    assert_eq!(pixel["scalar_type"], "U16");
    assert_eq!(pixel["stats"]["elements"], 4);
    assert_eq!(pixel["stats"]["min"], 256.0);
    assert_eq!(pixel["stats"]["max"], 1024.0);
    assert_eq!(pixel["stats"]["mean"], 640.0);
    assert_eq!(pixel["histogram"]["kind"], "u16_high_byte");
    let counts = pixel["histogram"]["counts"].as_array().expect("counts");
    assert_eq!(counts[1], 1);
    assert_eq!(counts[2], 1);
    assert_eq!(counts[3], 1);
    assert_eq!(counts[4], 1);
}

#[test]
fn parses_implicit_vr_dataset_and_raw_extension_fallback() {
    let pixels = [10u8, 20, 30, 40];
    let dataset = sample_dataset(false, Endian::Little, "Implicit^Patient", &pixels);
    let bytes = part10("1.2.840.10008.1.2", &dataset);
    let value = parse_dicom(&bytes).expect("implicit VR DICOM");
    assert_eq!(value["explicit_vr"], false);
    assert_eq!(value["endianness"], "little");
    assert_eq!(value["metadata"]["patient_name"], "Implicit^Patient");
    assert_eq!(value["metadata"]["rows"], 2);
    assert_eq!(value["metadata"]["bits_allocated"], 8);
    assert_eq!(value["pixel_data"]["sha256"], sha256_hex(&pixels));
    assert_eq!(value["pixel_data"]["stats"]["mean"], 25.0);

    // A raw dataset without the 128-byte preamble is accepted when the
    // structural validation succeeds.
    let raw = sample_dataset(false, Endian::Little, "Raw^Patient", &pixels);
    assert!(looks_like_dicom(&raw));
    let value = parse_dicom(&raw).expect("raw implicit dataset");
    assert_eq!(value["part10"], false);
    assert_eq!(value["explicit_vr"], false);
    assert_eq!(value["metadata"]["patient_name"], "Raw^Patient");
    assert_eq!(value["meta_elements"], json!([]));
}

fn sequence_fixture() -> Vec<u8> {
    let mut dataset = Vec::new();
    dataset.extend_from_slice(&explicit_element(
        0x0010,
        0x0010,
        "PN",
        b"Seq^Patient",
        Endian::Little,
    ));
    // Defined-length sequence with a defined-length item.
    let mut nested_item_content = Vec::new();
    nested_item_content.extend_from_slice(&explicit_element(
        0x0008,
        0x103E,
        "LO",
        b"Nested Series",
        Endian::Little,
    ));
    let mut defined_sq_value = Vec::new();
    defined_sq_value.extend_from_slice(&item_tag(
        0xE000,
        nested_item_content.len() as u32,
        Endian::Little,
    ));
    defined_sq_value.extend_from_slice(&nested_item_content);
    dataset.extend_from_slice(&explicit_element(
        0x0008,
        0x1115,
        "SQ",
        &defined_sq_value,
        Endian::Little,
    ));
    // Undefined-length sequence with an undefined-length item and delimiters.
    let mut undefined_sq_value = Vec::new();
    undefined_sq_value.extend_from_slice(&item_tag(0xE000, UNDEFINED_LEN, Endian::Little));
    undefined_sq_value.extend_from_slice(&explicit_element(
        0x0008,
        0x0018,
        "UI",
        b"1.2.3\0",
        Endian::Little,
    ));
    undefined_sq_value.extend_from_slice(&item_tag(0xE00D, 0, Endian::Little));
    undefined_sq_value.extend_from_slice(&item_tag(0xE0DD, 0, Endian::Little));
    dataset.extend_from_slice(&explicit_undefined_element(
        0x0008,
        0x1140,
        "SQ",
        &undefined_sq_value,
        Endian::Little,
    ));
    dataset.extend_from_slice(&explicit_element(
        0x0010,
        0x0020,
        "LO",
        b"AfterSeq",
        Endian::Little,
    ));
    part10("1.2.840.10008.1.2.1", &dataset)
}

#[test]
fn parses_defined_and_undefined_sequences_with_delimiters() {
    let bytes = sequence_fixture();
    let value = parse_dicom(&bytes).expect("sequence DICOM");
    assert_eq!(value["metadata"]["patient_name"], "Seq^Patient");
    assert_eq!(value["metadata"]["patient_id"], "AfterSeq");
    let elements = value["elements"].as_array().expect("elements");
    let defined = elements
        .iter()
        .find(|item| item["tag"] == "0008,1115")
        .expect("defined sequence");
    assert_eq!(defined["vr"], "SQ");
    assert_eq!(defined["value"]["item_count"], 1);
    assert!(defined["value"].get("undefined_length").is_none());
    let first_item = &defined["value"]["items"][0]["elements"][0];
    assert_eq!(first_item["tag"], "0008,103E");
    assert_eq!(first_item["value"], "Nested Series");
    let undefined = elements
        .iter()
        .find(|item| item["tag"] == "0008,1140")
        .expect("undefined sequence");
    assert_eq!(undefined["undefined_length"], true);
    assert_eq!(undefined["value"]["item_count"], 1);
    assert_eq!(
        undefined["value"]["items"][0]["elements"][0]["tag"],
        "0008,0018"
    );
}

#[test]
fn tolerates_odd_length_values_and_rejects_malformed_inputs() {
    let mut dataset = Vec::new();
    dataset.extend_from_slice(&explicit_element(
        0x0010,
        0x0010,
        "PN",
        b"A^B",
        Endian::Little,
    ));
    dataset.extend_from_slice(&explicit_element(
        0x0010,
        0x0020,
        "LO",
        b"ID",
        Endian::Little,
    ));
    let bytes = part10("1.2.840.10008.1.2.1", &dataset);
    let value = parse_dicom(&bytes).expect("odd length tolerated");
    assert_eq!(value["metadata"]["patient_name"], "A^B");
    assert_eq!(value["metadata"]["patient_id"], "ID");

    // Truncated value length.
    let mut truncated = part10("1.2.840.10008.1.2.1", &[]);
    let mut element = Vec::new();
    put_u16(&mut element, 0x7FE0, Endian::Little);
    put_u16(&mut element, 0x0010, Endian::Little);
    element.extend_from_slice(b"OW");
    element.extend_from_slice(&[0, 0]);
    put_u32(&mut element, 100, Endian::Little);
    element.extend_from_slice(&[1, 2, 3, 4]);
    truncated.extend_from_slice(&element);
    assert!(parse_dicom(&truncated).is_err());

    // Missing delimiter length must be zero.
    let mut bad_delimiter = Vec::new();
    bad_delimiter.extend_from_slice(&item_tag(0xE000, UNDEFINED_LEN, Endian::Little));
    bad_delimiter.extend_from_slice(&explicit_element(
        0x0010,
        0x0010,
        "PN",
        b"X",
        Endian::Little,
    ));
    bad_delimiter.extend_from_slice(&item_tag(0xE00D, 4, Endian::Little));
    bad_delimiter.extend_from_slice(&item_tag(0xE0DD, 0, Endian::Little));
    let mut dataset =
        explicit_undefined_element(0x0008, 0x1140, "SQ", &bad_delimiter, Endian::Little);
    dataset.extend_from_slice(&explicit_element(
        0x0010,
        0x0020,
        "LO",
        b"ID",
        Endian::Little,
    ));
    assert!(parse_dicom(&part10("1.2.840.10008.1.2.1", &dataset)).is_err());

    // Truncated meta header.
    let mut short = vec![0u8; 128];
    short.extend_from_slice(b"DICM");
    short.extend_from_slice(&[0, 2, 0, 0]);
    assert!(parse_dicom(&short).is_err());
    assert!(parse_dicom(b"").is_err());
    assert!(parse_dicom(b"not a dicom file").is_err());
}

#[test]
fn bounded_sequence_depth_returns_error() {
    let mut inner = explicit_element(0x0010, 0x0010, "PN", b"Deep", Endian::Little);
    for _ in 0..(MAX_DEPTH + 2) {
        let mut item = item_tag(0xE000, inner.len() as u32, Endian::Little);
        item.extend_from_slice(&inner);
        inner = explicit_element(0x0008, 0x1115, "SQ", &item, Endian::Little);
    }
    let bytes = part10("1.2.840.10008.1.2.1", &inner);
    let error = parse_dicom(&bytes).expect_err("depth limit");
    assert!(error.contains("nesting"), "{error}");
}

#[test]
fn dicom_survives_generic_malformed_corpus() {
    let pixels = [0u8, 0, 1, 0, 2, 0, 3, 0];
    let seed = sample_dataset(true, Endian::Little, "Doe^Jane", &pixels);
    malicious::audit_parser("dicom", &seed, &[], parse_dicom);
    let implicit = sample_dataset(false, Endian::Little, "Roe^Jane", &pixels);
    malicious::audit_parser("dicom-implicit", &implicit, &[], parse_dicom);
}
