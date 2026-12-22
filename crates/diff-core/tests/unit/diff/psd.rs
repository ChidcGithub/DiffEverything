//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_i16(out: &mut Vec<u8>, value: i16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_padded_len(out: &mut Vec<u8>, length: usize, version: u16) {
    if version == 2 {
        put_u64(out, length as u64);
    } else {
        put_u32(out, length as u32);
    }
}

fn put_pascal(out: &mut Vec<u8>, name: &str, padding: usize) {
    let bytes = name.as_bytes();
    out.push(bytes.len() as u8);
    out.extend_from_slice(bytes);
    let consumed = 1 + bytes.len();
    let remainder = consumed % padding;
    if remainder != 0 {
        out.extend(std::iter::repeat_n(0u8, padding - remainder));
    }
}

fn resource_block(id: u16, name: &str, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"8BIM");
    put_u16(&mut out, id);
    put_pascal(&mut out, name, 2);
    put_u32(&mut out, data.len() as u32);
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

fn tagged_block(version: u16, key: &str, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"8BIM");
    out.extend_from_slice(key.as_bytes());
    if version == 2 && is_psb_big_tag(key) {
        put_u64(&mut out, data.len() as u64);
    } else {
        put_u32(&mut out, data.len() as u32);
    }
    out.extend_from_slice(data);
    out
}

fn utf16_name_data(name: &str) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut out = Vec::new();
    put_u32(&mut out, units.len() as u32);
    for unit in units {
        put_u16(&mut out, unit);
    }
    out
}

struct LayerSpec {
    name: &'static str,
    unicode_name: Option<&'static str>,
    bounds: (i32, i32, i32, i32),
    opacity: u8,
    visible: bool,
    channels: Vec<(i16, Vec<u8>)>,
    section_type: Option<u32>,
    layer_id: Option<u32>,
}

impl LayerSpec {
    fn simple(name: &'static str, bounds: (i32, i32, i32, i32), pixel: &[u8]) -> Self {
        Self {
            name,
            unicode_name: None,
            bounds,
            opacity: 255,
            visible: true,
            channels: vec![(0, pixel.to_vec()), (-1, pixel.to_vec())],
            section_type: None,
            layer_id: None,
        }
    }
}

fn build_psd(
    version: u16,
    width: u32,
    height: u32,
    layers: &[LayerSpec],
    resources: &[Vec<u8>],
    merged_alpha: bool,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"8BPS");
    put_u16(&mut out, version);
    out.extend_from_slice(&[0u8; 6]);
    put_u16(&mut out, 4);
    put_u32(&mut out, height);
    put_u32(&mut out, width);
    put_u16(&mut out, 8);
    put_u16(&mut out, 3);
    // Empty color mode data.
    put_u32(&mut out, 0);
    // Image resources.
    let mut resource_section = Vec::new();
    for block in resources {
        resource_section.extend_from_slice(block);
    }
    put_u32(&mut out, resource_section.len() as u32);
    out.extend_from_slice(&resource_section);

    let mut layer_records = Vec::new();
    let mut channel_data = Vec::new();
    for layer in layers {
        put_i32(&mut layer_records, layer.bounds.0);
        put_i32(&mut layer_records, layer.bounds.1);
        put_i32(&mut layer_records, layer.bounds.2);
        put_i32(&mut layer_records, layer.bounds.3);
        put_u16(&mut layer_records, layer.channels.len() as u16);
        for (id, pixel) in &layer.channels {
            put_i16(&mut layer_records, *id);
            let length = 2 + pixel.len();
            if version == 2 {
                put_u64(&mut layer_records, length as u64);
            } else {
                put_u32(&mut layer_records, length as u32);
            }
        }
        layer_records.extend_from_slice(b"8BIM");
        layer_records.extend_from_slice(b"norm");
        layer_records.push(layer.opacity);
        layer_records.push(0);
        layer_records.push(if layer.visible { 0 } else { 0x02 });
        layer_records.push(0);
        let mut extra = Vec::new();
        put_u32(&mut extra, 0); // mask data
        put_u32(&mut extra, 0); // blending ranges
        put_pascal(&mut extra, layer.name, 4);
        if let Some(unicode) = layer.unicode_name {
            extra.extend_from_slice(&tagged_block(version, "luni", &utf16_name_data(unicode)));
        }
        if let Some(kind) = layer.section_type {
            let mut data = Vec::new();
            put_u32(&mut data, kind);
            extra.extend_from_slice(&tagged_block(version, "lsct", &data));
        }
        if let Some(layer_id) = layer.layer_id {
            let mut data = Vec::new();
            put_u32(&mut data, layer_id);
            extra.extend_from_slice(&tagged_block(version, "lyid", &data));
        }
        if extra.len() % 2 == 1 {
            extra.push(0);
        }
        put_u32(&mut layer_records, extra.len() as u32);
        layer_records.extend_from_slice(&extra);
        for (_, pixel) in &layer.channels {
            put_u16(&mut channel_data, 0); // raw compression
            channel_data.extend_from_slice(pixel);
        }
    }

    let layer_mask_body = if layers.is_empty() {
        Vec::new()
    } else {
        let mut layer_info = Vec::new();
        let count = if merged_alpha {
            -(layers.len() as i16)
        } else {
            layers.len() as i16
        };
        put_i16(&mut layer_info, count);
        layer_info.extend_from_slice(&layer_records);
        layer_info.extend_from_slice(&channel_data);
        while layer_info.len() % 4 != 0 {
            layer_info.push(0);
        }
        let mut body = Vec::new();
        put_padded_len(&mut body, layer_info.len(), version);
        body.extend_from_slice(&layer_info);
        body
    };
    put_padded_len(&mut out, layer_mask_body.len(), version);
    out.extend_from_slice(&layer_mask_body);

    // Merged image data: raw compression followed by a small payload.
    put_u16(&mut out, 0);
    out.extend_from_slice(&[1, 2, 3, 4]);
    out
}

#[test]
fn parses_psd_header_resources_layers_and_pixels() {
    let mut resolution = Vec::new();
    put_u32(&mut resolution, 300 << 16);
    put_u16(&mut resolution, 1);
    put_u16(&mut resolution, 1);
    put_u32(&mut resolution, 150 << 16);
    put_u16(&mut resolution, 1);
    put_u16(&mut resolution, 2);
    let resources = vec![
        resource_block(1005, "", &resolution),
        resource_block(1060, "xmp", b"<x:xmpmeta/>"),
        resource_block(9999, "custom", &[1, 2, 3]),
    ];
    let mut layer = LayerSpec::simple("Background", (0, 0, 4, 6), &[10, 20, 30, 40]);
    layer.unicode_name = Some("Background ü");
    layer.layer_id = Some(7);
    let folder = LayerSpec {
        name: "Group",
        unicode_name: None,
        bounds: (0, 0, 0, 0),
        opacity: 128,
        visible: false,
        channels: vec![(0, Vec::new())],
        section_type: Some(1),
        layer_id: Some(8),
    };
    let bytes = build_psd(1, 640, 480, &[layer, folder], &resources, false);
    let value = parse_psd(&bytes).unwrap();
    assert_eq!(value["format"], "psd");
    assert_eq!(value["version"], 1);
    assert_eq!(value["width"], 640);
    assert_eq!(value["height"], 480);
    assert_eq!(value["depth"], 8);
    assert_eq!(value["color_mode"]["name"], "rgb");
    assert_eq!(value["resource_count"], 3);
    let parsed_resources = value["resources"].as_array().unwrap();
    assert_eq!(parsed_resources.len(), 3);
    assert_eq!(parsed_resources[0]["id"], 1005);
    assert_eq!(parsed_resources[0]["label"], "resolution_info");
    assert_eq!(value["resolution"]["horizontal"], 300.0);
    assert_eq!(value["resolution"]["width_unit"], 1);
    assert_eq!(value["resolution"]["height_unit"], 2);
    assert_eq!(value["layer_count"], 2);
    assert_eq!(value["merged_alpha"], false);
    let layers = value["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0]["name"], "Background ü");
    assert_eq!(layers[0]["bounds"]["width"], 6);
    assert_eq!(layers[0]["bounds"]["height"], 4);
    assert_eq!(layers[0]["blend_mode"], "norm");
    assert_eq!(layers[0]["opacity"], 255);
    assert_eq!(layers[0]["visible"], true);
    assert_eq!(layers[0]["layer_id"], 7);
    assert_eq!(layers[0]["channels"].as_array().unwrap().len(), 2);
    assert_eq!(layers[0]["channels"][0]["compression"], 0);
    assert_eq!(layers[0]["channels"][0]["compression_name"], "raw");
    assert_eq!(layers[0]["pixel_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(layers[1]["name"], "Group");
    assert_eq!(layers[1]["section_type"], 1);
    assert_eq!(layers[1]["section_type_name"], "open_folder");
    assert_eq!(layers[1]["opacity"], 128);
    assert_eq!(layers[1]["visible"], false);
    assert_eq!(value["merged_image"]["compression_name"], "raw");
    assert_eq!(value["merged_image"]["size"], 4);
    assert_eq!(parse_psd(&bytes).unwrap(), value);
}

#[test]
fn parses_psb_and_negative_layer_count_merged_alpha() {
    let layer = LayerSpec::simple("Big", (0, 0, 100, 200), &[9, 8, 7]);
    let bytes = build_psd(2, 40_000, 30_000, &[layer], &[], true);
    let value = parse_psd(&bytes).unwrap();
    assert_eq!(value["format"], "psb");
    assert_eq!(value["version"], 2);
    assert_eq!(value["width"], 40_000);
    assert_eq!(value["height"], 30_000);
    assert_eq!(value["layer_count"], 1);
    assert_eq!(value["merged_alpha"], true);
    assert_eq!(value["layers"][0]["bounds"]["width"], 200);
    assert_eq!(value["layers"][0]["bounds"]["height"], 100);
}

#[test]
fn psd_without_layers_parses() {
    let bytes = build_psd(1, 8, 8, &[], &[], false);
    let value = parse_psd(&bytes).unwrap();
    assert_eq!(value["layer_count"], 0);
    assert!(value["layers"].as_array().unwrap().is_empty());
    assert_eq!(value["resource_count"], 0);
}

#[test]
fn psd_rejects_malformed_inputs() {
    let valid = build_psd(1, 8, 8, &[], &[], false);
    assert!(parse_psd(&[]).is_err());
    assert!(parse_psd(b"8BPS").is_err());
    assert!(parse_psd(&valid[..valid.len() - 6]).is_err());

    let mut bad_signature = valid.clone();
    bad_signature[0..4].copy_from_slice(b"8BPX");
    assert!(parse_psd(&bad_signature).is_err());

    let mut bad_version = valid.clone();
    bad_version[4..6].copy_from_slice(&3u16.to_be_bytes());
    assert!(parse_psd(&bad_version).is_err());

    let mut bad_reserved = valid.clone();
    bad_reserved[6] = 1;
    assert!(parse_psd(&bad_reserved).is_err());

    let mut zero_width = valid.clone();
    zero_width[18..22].copy_from_slice(&0u32.to_be_bytes());
    assert!(parse_psd(&zero_width).is_err());

    let mut bad_depth = valid.clone();
    bad_depth[22..24].copy_from_slice(&7u16.to_be_bytes());
    assert!(parse_psd(&bad_depth).is_err());

    let mut bad_color_mode = valid.clone();
    bad_color_mode[24..26].copy_from_slice(&12u16.to_be_bytes());
    assert!(parse_psd(&bad_color_mode).is_err());

    let mut bad_compression = valid.clone();
    let tail = bad_compression.len() - 6;
    bad_compression[tail..tail + 2].copy_from_slice(&9u16.to_be_bytes());
    assert!(parse_psd(&bad_compression).is_err());

    let mut bad_resource_signature =
        build_psd(1, 8, 8, &[], &[resource_block(1000, "", b"x")], false);
    let resource_offset = 26 + 4 + 4;
    bad_resource_signature[resource_offset..resource_offset + 4].copy_from_slice(b"BIM8");
    assert!(parse_psd(&bad_resource_signature).is_err());

    // Layer count above the bounded parser limit.
    let mut too_many_layers = Vec::new();
    too_many_layers.extend_from_slice(b"8BPS");
    put_u16(&mut too_many_layers, 1);
    too_many_layers.extend_from_slice(&[0u8; 6]);
    put_u16(&mut too_many_layers, 4);
    put_u32(&mut too_many_layers, 8);
    put_u32(&mut too_many_layers, 8);
    put_u16(&mut too_many_layers, 8);
    put_u16(&mut too_many_layers, 3);
    put_u32(&mut too_many_layers, 0);
    put_u32(&mut too_many_layers, 0);
    put_u32(&mut too_many_layers, 12);
    put_u32(&mut too_many_layers, 4);
    put_i16(&mut too_many_layers, 2049);
    put_u32(&mut too_many_layers, 0);
    put_u16(&mut too_many_layers, 0);
    too_many_layers.extend_from_slice(&[0, 0, 0, 0]);
    assert!(parse_psd(&too_many_layers).is_err());
}

#[test]
fn psd_output_is_deterministic() {
    let layer = LayerSpec::simple("Layer", (1, 2, 3, 4), &[1, 2, 3, 4]);
    let bytes = build_psd(
        1,
        16,
        16,
        &[layer],
        &[resource_block(1039, "icc", &[0, 1, 2, 3])],
        false,
    );
    let first = parse_psd(&bytes).unwrap();
    let second = parse_psd(&bytes).unwrap();
    assert_eq!(
        serde_json::to_string(&first).unwrap(),
        serde_json::to_string(&second).unwrap()
    );
}
