//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

#[derive(Clone)]
struct TestEntry {
    width: u8,
    height: u8,
    color_count: u8,
    reserved: u8,
    field_a: u16,
    field_b: u16,
    payload: Vec<u8>,
    size_override: Option<u32>,
    offset_override: Option<u32>,
}

impl TestEntry {
    fn icon(width: u8, height: u8, bit_count: u16, payload: Vec<u8>) -> Self {
        Self {
            width,
            height,
            color_count: 0,
            reserved: 0,
            field_a: 1,
            field_b: bit_count,
            payload,
            size_override: None,
            offset_override: None,
        }
    }

    fn cursor(width: u8, height: u8, hotspot_x: u16, hotspot_y: u16, payload: Vec<u8>) -> Self {
        Self {
            width,
            height,
            color_count: 0,
            reserved: 0,
            field_a: hotspot_x,
            field_b: hotspot_y,
            payload,
            size_override: None,
            offset_override: None,
        }
    }

    fn color_count(mut self, color_count: u8) -> Self {
        self.color_count = color_count;
        self
    }

    fn reserved(mut self, reserved: u8) -> Self {
        self.reserved = reserved;
        self
    }

    fn size(mut self, size: u32) -> Self {
        self.size_override = Some(size);
        self
    }

    fn offset(mut self, offset: u32) -> Self {
        self.offset_override = Some(offset);
        self
    }
}

fn build_container(image_type: u16, entries: &[TestEntry]) -> Vec<u8> {
    let mut output = Vec::new();
    output.extend_from_slice(&0u16.to_le_bytes());
    output.extend_from_slice(&image_type.to_le_bytes());
    output.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    let mut next_offset = (ICO_HEADER_BYTES + entries.len() * ICO_ENTRY_BYTES) as u32;
    for entry in entries {
        output.push(entry.width);
        output.push(entry.height);
        output.push(entry.color_count);
        output.push(entry.reserved);
        output.extend_from_slice(&entry.field_a.to_le_bytes());
        output.extend_from_slice(&entry.field_b.to_le_bytes());
        let size = entry.size_override.unwrap_or(entry.payload.len() as u32);
        output.extend_from_slice(&size.to_le_bytes());
        output.extend_from_slice(&entry.offset_override.unwrap_or(next_offset).to_le_bytes());
        next_offset += entry.payload.len() as u32;
    }
    for entry in entries {
        output.extend_from_slice(&entry.payload);
    }
    output
}

fn dib_payload(header_size: u32, width: i32, height: i32, bit_count: u16) -> Vec<u8> {
    let mut data = vec![0u8; header_size as usize];
    data[0..4].copy_from_slice(&header_size.to_le_bytes());
    if header_size == 12 {
        data[4..6].copy_from_slice(&(width as u16).to_le_bytes());
        data[6..8].copy_from_slice(&(height as u16).to_le_bytes());
        data[8..10].copy_from_slice(&1u16.to_le_bytes());
        data[10..12].copy_from_slice(&bit_count.to_le_bytes());
    } else {
        data[4..8].copy_from_slice(&width.to_le_bytes());
        data[8..12].copy_from_slice(&height.to_le_bytes());
        data[12..14].copy_from_slice(&1u16.to_le_bytes());
        data[14..16].copy_from_slice(&bit_count.to_le_bytes());
    }
    data
}

fn png_payload(width: u32, height: u32) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(PNG_SIGNATURE);
    data.extend_from_slice(&13u32.to_be_bytes());
    data.extend_from_slice(b"IHDR");
    data.extend_from_slice(&width.to_be_bytes());
    data.extend_from_slice(&height.to_be_bytes());
    data.extend_from_slice(&[8, 6, 0, 0, 0]);
    let crc = crc32(&data[12..29]);
    data.extend_from_slice(&crc.to_be_bytes());
    data
}

#[test]
fn parses_icon_directory() {
    let bytes = std::fs::read(fixture("images/diffoscope-test1.ico")).unwrap();
    let value = parse_ico(&bytes).unwrap();
    assert_eq!(value["format"], "ico");
    assert_eq!(value["type"], "icon");
    assert_eq!(value["image_count"], 1);
    assert_eq!(value["images"][0]["width"], 16);
    assert_eq!(value["images"][0]["planes"], 0);
    assert_eq!(value["images"][0]["bit_count"], 0);
    assert_eq!(value["images"][0]["color_count"], 16);
    assert_eq!(value["images"][0]["dib_bit_count"], 4);
    assert_eq!(value["images"][0]["format"], "bmp");
    assert_eq!(value["images"][0]["dib_height"], 16);
    assert_eq!(value["images"][0]["size"], 296);
    assert_eq!(value["images"][0]["digest"].as_str().unwrap().len(), 16);
}

#[test]
fn rejects_truncated_ico() {
    let bytes = std::fs::read(fixture("images/diffoscope-test1.ico")).unwrap();
    assert!(parse_ico(&bytes[..10]).is_err());
}

#[test]
fn rejects_invalid_header_and_directory() {
    let payload = dib_payload(40, 16, 32, 4);
    let valid = build_container(ICO_TYPE_ICON, &[TestEntry::icon(16, 16, 4, payload)]);

    let mut bad_reserved = valid.clone();
    bad_reserved[0] = 1;
    assert!(parse_ico(&bad_reserved).is_err());

    let mut bad_type = valid.clone();
    bad_type[2] = 3;
    assert!(parse_ico(&bad_type).is_err());

    let empty = [0u8, 0, 1, 0, 0, 0];
    assert!(parse_ico(&empty).is_err());

    let mut claimed_two = valid;
    claimed_two[4..6].copy_from_slice(&2u16.to_le_bytes());
    assert!(parse_ico(&claimed_two).is_err());
}

#[test]
fn rejects_invalid_directory_entries() {
    let payload = dib_payload(40, 16, 32, 4);

    let reserved = build_container(
        ICO_TYPE_ICON,
        &[TestEntry::icon(16, 16, 4, payload.clone()).reserved(1)],
    );
    assert!(parse_ico(&reserved).is_err());

    let empty_payload = build_container(
        ICO_TYPE_ICON,
        &[TestEntry::icon(16, 16, 4, payload.clone()).size(0)],
    );
    assert!(parse_ico(&empty_payload).is_err());

    let overlaps_directory = build_container(
        ICO_TYPE_ICON,
        &[TestEntry::icon(16, 16, 4, payload.clone()).offset(6)],
    );
    assert!(parse_ico(&overlaps_directory).is_err());

    let out_of_range = build_container(
        ICO_TYPE_ICON,
        &[TestEntry::icon(16, 16, 4, payload.clone()).offset(1_000_000)],
    );
    assert!(parse_ico(&out_of_range).is_err());

    let overflowing = build_container(
        ICO_TYPE_ICON,
        &[TestEntry::icon(16, 16, 4, payload).offset(u32::MAX)],
    );
    assert!(parse_ico(&overflowing).is_err());
}

#[test]
fn rejects_overlapping_payload_ranges() {
    let payload = dib_payload(40, 16, 32, 4);
    let mut bytes = build_container(
        ICO_TYPE_ICON,
        &[
            TestEntry::icon(16, 16, 4, payload.clone()),
            TestEntry::icon(24, 24, 8, payload),
        ],
    );
    let first_offset = ICO_HEADER_BYTES + 2 * ICO_ENTRY_BYTES;
    let second_entry = ICO_HEADER_BYTES + ICO_ENTRY_BYTES;
    bytes[second_entry + 12..second_entry + 16]
        .copy_from_slice(&(first_offset as u32).to_le_bytes());
    assert!(parse_ico(&bytes).is_err());
}

#[test]
fn parses_cursor_hotspots() {
    let payload = png_payload(32, 32);
    let bytes = build_container(
        ICO_TYPE_CURSOR,
        &[TestEntry::cursor(32, 32, 5, 7, payload.clone())],
    );
    let value = parse_ico(&bytes).unwrap();
    assert_eq!(value["format"], "ico");
    assert_eq!(value["type"], "cursor");
    assert_eq!(value["image_count"], 1);
    let image = &value["images"][0];
    assert_eq!(image["width"], 32);
    assert_eq!(image["height"], 32);
    assert_eq!(image["hotspot_x"], 5);
    assert_eq!(image["hotspot_y"], 7);
    assert!(image.get("planes").is_none());
    assert!(image.get("bit_count").is_none());
    assert_eq!(image["format"], "png");
    assert_eq!(image["png_width"], 32);
    assert_eq!(image["png_height"], 32);
    assert_eq!(image["png_bit_depth"], 8);
    assert_eq!(image["png_color_type"], 6);
    assert_eq!(image["size"], payload.len());
    assert_eq!(image["digest"].as_str().unwrap().len(), 16);
}

#[test]
fn parses_png_and_dib_payloads() {
    let bytes = build_container(
        ICO_TYPE_ICON,
        &[
            TestEntry::icon(48, 48, 32, dib_payload(40, 48, 96, 32)),
            TestEntry::icon(16, 16, 0, png_payload(16, 16)),
        ],
    );
    let value = parse_ico(&bytes).unwrap();
    let images = value["images"].as_array().unwrap();
    assert_eq!(images.len(), 2);
    assert_eq!(images[0]["width"], 16);
    assert_eq!(images[0]["height"], 16);
    assert_eq!(images[0]["format"], "png");
    assert_eq!(images[0]["png_width"], 16);
    assert_eq!(images[0]["png_height"], 16);
    assert_eq!(images[0]["planes"], 1);
    assert_eq!(images[0]["bit_count"], 0);
    assert_eq!(images[1]["width"], 48);
    assert_eq!(images[1]["height"], 48);
    assert_eq!(images[1]["format"], "bmp");
    assert_eq!(images[1]["dib_width"], 48);
    assert_eq!(images[1]["dib_height"], 48);
    assert_eq!(images[1]["dib_bit_count"], 32);
    assert_eq!(images[1]["bit_count"], 32);
}

#[test]
fn parses_core_dib_and_keeps_unknown_payload_raw() {
    let mut unknown = 14u32.to_le_bytes().to_vec();
    unknown.resize(20, 0xaa);
    let bytes = build_container(
        ICO_TYPE_ICON,
        &[
            TestEntry::icon(16, 16, 4, dib_payload(12, 16, 32, 4)),
            TestEntry::icon(8, 8, 8, unknown),
        ],
    );
    let value = parse_ico(&bytes).unwrap();
    let images = value["images"].as_array().unwrap();
    assert_eq!(images[0]["width"], 8);
    assert_eq!(images[0]["format"], "raw");
    assert_eq!(images[0]["digest"].as_str().unwrap().len(), 16);
    assert_eq!(images[1]["width"], 16);
    assert_eq!(images[1]["format"], "bmp");
    assert_eq!(images[1]["dib_width"], 16);
    assert_eq!(images[1]["dib_height"], 16);
    assert_eq!(images[1]["dib_bit_count"], 4);
}

#[test]
fn rejects_malformed_png_and_dib_payloads() {
    let png = png_payload(16, 16);

    let truncated_png = png[..20].to_vec();
    assert!(
        parse_ico(&build_container(
            ICO_TYPE_ICON,
            &[TestEntry::icon(16, 16, 0, truncated_png)]
        ))
        .unwrap_err()
        .contains("PNG")
    );

    let mut bad_checksum = png.clone();
    let last = bad_checksum.len() - 1;
    bad_checksum[last] ^= 0xff;
    assert!(
        parse_ico(&build_container(
            ICO_TYPE_ICON,
            &[TestEntry::icon(16, 16, 0, bad_checksum)]
        ))
        .unwrap_err()
        .contains("checksum")
    );

    let mut bad_chunk = png.clone();
    bad_chunk[12..16].copy_from_slice(b"IDAT");
    assert!(
        parse_ico(&build_container(
            ICO_TYPE_ICON,
            &[TestEntry::icon(16, 16, 0, bad_chunk)]
        ))
        .is_err()
    );

    let mut zero_dimensions = png;
    zero_dimensions[16..20].copy_from_slice(&0u32.to_be_bytes());
    let crc = crc32(&zero_dimensions[12..29]);
    zero_dimensions[29..33].copy_from_slice(&crc.to_be_bytes());
    assert!(
        parse_ico(&build_container(
            ICO_TYPE_ICON,
            &[TestEntry::icon(16, 16, 0, zero_dimensions)]
        ))
        .unwrap_err()
        .contains("dimensions")
    );

    let truncated_dib = dib_payload(40, 16, 32, 4)[..20].to_vec();
    assert!(
        parse_ico(&build_container(
            ICO_TYPE_ICON,
            &[TestEntry::icon(16, 16, 4, truncated_dib)]
        ))
        .unwrap_err()
        .contains("DIB")
    );

    let zero_width = dib_payload(40, 0, 32, 4);
    assert!(
        parse_ico(&build_container(
            ICO_TYPE_ICON,
            &[TestEntry::icon(16, 16, 4, zero_width)]
        ))
        .unwrap_err()
        .contains("dimensions")
    );

    let zero_height = dib_payload(40, 16, 0, 4);
    assert!(
        parse_ico(&build_container(
            ICO_TYPE_ICON,
            &[TestEntry::icon(16, 16, 4, zero_height)]
        ))
        .is_err()
    );
}

#[test]
fn sorts_entries_canonically_and_keeps_duplicates() {
    let payload = dib_payload(40, 16, 32, 4);
    let first = TestEntry::icon(16, 16, 4, payload.clone()).color_count(16);
    let second = TestEntry::icon(16, 16, 4, payload).color_count(0);

    let forward = build_container(ICO_TYPE_ICON, &[first.clone(), second.clone()]);
    let backward = build_container(ICO_TYPE_ICON, &[second, first]);
    let forward_value = parse_ico(&forward).unwrap();
    let backward_value = parse_ico(&backward).unwrap();
    assert_eq!(forward_value, backward_value);
    assert_eq!(forward_value["images"][0]["color_count"], 0);
    assert_eq!(forward_value["images"][1]["color_count"], 16);

    let duplicate_payload = dib_payload(40, 16, 32, 4);
    let duplicate = build_container(
        ICO_TYPE_ICON,
        &[
            TestEntry::icon(16, 16, 4, duplicate_payload.clone()).color_count(8),
            TestEntry::icon(16, 16, 4, duplicate_payload).color_count(8),
        ],
    );
    let duplicate_value = parse_ico(&duplicate).unwrap();
    assert_eq!(duplicate_value["image_count"], 2);
    assert_eq!(duplicate_value["images"][0], duplicate_value["images"][1]);
}
