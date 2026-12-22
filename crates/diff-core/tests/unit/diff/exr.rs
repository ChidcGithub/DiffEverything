//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

fn attribute(out: &mut Vec<u8>, name: &str, typ: &str, data: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.extend_from_slice(typ.as_bytes());
    out.push(0);
    out.extend_from_slice(&(data.len() as i32).to_le_bytes());
    out.extend_from_slice(data);
}

fn chlist(channels: &[(&str, i32, u8, i32, i32)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, pixel_type, p_linear, x_sampling, y_sampling) in channels {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.extend_from_slice(&pixel_type.to_le_bytes());
        out.push(*p_linear);
        out.extend_from_slice(&[0, 0, 0]);
        out.extend_from_slice(&x_sampling.to_le_bytes());
        out.extend_from_slice(&y_sampling.to_le_bytes());
    }
    out.push(0);
    out
}

fn box2i(x_min: i32, y_min: i32, x_max: i32, y_max: i32) -> Vec<u8> {
    let mut out = Vec::new();
    for value in [x_min, y_min, x_max, y_max] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn v2f(x: f32, y: f32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    out
}

fn tiledesc(x: u32, y: u32, mode: u8) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    out.push(mode);
    out
}

fn base_header_attributes(
    width: u32,
    height: u32,
    compression: u8,
    channels: &[(&str, i32, u8, i32, i32)],
) -> Vec<(&'static str, &'static str, Vec<u8>)> {
    vec![
        ("channels", "chlist", chlist(channels)),
        ("compression", "compression", vec![compression]),
        (
            "dataWindow",
            "box2i",
            box2i(0, 0, width as i32 - 1, height as i32 - 1),
        ),
        (
            "displayWindow",
            "box2i",
            box2i(0, 0, width as i32 - 1, height as i32 - 1),
        ),
        ("lineOrder", "lineOrder", vec![0]),
        ("pixelAspectRatio", "float", (1.0f32).to_le_bytes().to_vec()),
        ("screenWindowCenter", "v2f", v2f(0.0, 0.0)),
        (
            "screenWindowWidth",
            "float",
            (1.0f32).to_le_bytes().to_vec(),
        ),
    ]
}

fn encode_header(attrs: &[(&str, &str, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, typ, data) in attrs {
        attribute(&mut out, name, typ, data);
    }
    out.push(0);
    out
}

fn build_scanline_exr(
    width: u32,
    height: u32,
    compression: u8,
    extra: &[(&str, &str, Vec<u8>)],
) -> Vec<u8> {
    let channels = [("R", 1, 0u8, 1, 1), ("G", 2, 1, 1, 1), ("B", 0, 0, 1, 1)];
    let mut attrs = base_header_attributes(width, height, compression, &channels);
    for (name, typ, data) in extra {
        attrs.push((*name, *typ, data.clone()));
    }
    let header = encode_header(&attrs);
    let mut out = Vec::new();
    out.extend_from_slice(&EXR_MAGIC.to_le_bytes());
    out.extend_from_slice(&EXR_VERSION.to_le_bytes());
    out.extend_from_slice(&header);
    let lines = lines_per_block(compression);
    let entries = u64::from(height).div_ceil(lines);
    let table_start = out.len();
    let table_len = entries as usize * 8;
    let chunk_start = table_start + table_len;
    for index in 0..entries {
        out.extend_from_slice(&(chunk_start as u64 + index).to_le_bytes());
    }
    out.extend_from_slice(b"chunk-payload-bytes");
    out
}

fn build_tiled_exr(width: u32, height: u32, tile_w: u32, tile_h: u32) -> Vec<u8> {
    let channels = [("Y", 1, 0u8, 1, 1)];
    let mut attrs = base_header_attributes(width, height, 0, &channels);
    attrs.push(("tiles", "tiledesc", tiledesc(tile_w, tile_h, 0)));
    let header = encode_header(&attrs);
    let mut out = Vec::new();
    out.extend_from_slice(&EXR_MAGIC.to_le_bytes());
    out.extend_from_slice(&(EXR_VERSION | FLAG_TILED).to_le_bytes());
    out.extend_from_slice(&header);
    let tiles = u64::from(width.div_ceil(tile_w)) * u64::from(height.div_ceil(tile_h));
    let table_start = out.len();
    let table_len = tiles as usize * 8;
    let chunk_start = table_start + table_len;
    for index in 0..tiles {
        out.extend_from_slice(&(chunk_start as u64 + index).to_le_bytes());
    }
    out.extend_from_slice(b"tile-payload-bytes");
    out
}

fn build_multipart_exr(parts: &[(&str, &str)]) -> Vec<u8> {
    let channels = [("R", 1, 0u8, 1, 1)];
    let mut out = Vec::new();
    out.extend_from_slice(&EXR_MAGIC.to_le_bytes());
    out.extend_from_slice(&(EXR_VERSION | FLAG_MULTIPART | FLAG_NON_IMAGE).to_le_bytes());
    for (part_name, part_type) in parts {
        let mut attrs = base_header_attributes(4, 2, 0, &channels);
        attrs.push(("name", "string", part_name.as_bytes().to_vec()));
        attrs.push(("type", "string", part_type.as_bytes().to_vec()));
        attrs.push(("version", "int", 1i32.to_le_bytes().to_vec()));
        attrs.push(("chunkCount", "int", 1i32.to_le_bytes().to_vec()));
        out.extend_from_slice(&encode_header(&attrs));
    }
    // Extra empty header terminator ends a multipart header list.
    out.push(0);
    let table_start = out.len();
    let table_len = parts.len() * 8;
    let chunk_start = table_start + table_len;
    for index in 0..parts.len() {
        out.extend_from_slice(&(chunk_start as u64 + index as u64).to_le_bytes());
    }
    out.extend_from_slice(b"multipart-chunk-data");
    out
}

#[test]
fn parses_scanline_exr_metadata_and_offset_table() {
    let extra = vec![
        ("frame", "int", 42i32.to_le_bytes().to_vec()),
        ("owner", "string", b"Alice".to_vec()),
        ("comments", "string", b"hello exr".to_vec()),
        ("custom.str", "string", b"custom value".to_vec()),
        ("custom.int", "int", 7i32.to_le_bytes().to_vec()),
        ("custom.float", "float", (1.5f32).to_le_bytes().to_vec()),
        ("custom.v2i", "v2i", {
            let mut data = Vec::new();
            data.extend_from_slice(&3i32.to_le_bytes());
            data.extend_from_slice(&4i32.to_le_bytes());
            data
        }),
        ("custom.unknown", "mystery", vec![1, 2, 3, 4]),
    ];
    let bytes = build_scanline_exr(32, 17, 3, &extra);
    let value = parse_exr(&bytes).unwrap();
    assert_eq!(value["format"], "exr");
    assert_eq!(value["version"], 2);
    assert_eq!(value["flags"]["tiled"], false);
    assert_eq!(value["flags"]["multipart"], false);
    assert_eq!(value["flags"]["deep"], false);
    assert_eq!(value["part_count"], 1);
    let header = &value["headers"][0];
    let channels = header["channels"].as_array().unwrap();
    assert_eq!(channels.len(), 3);
    assert_eq!(channels[0]["name"], "B");
    assert_eq!(channels[0]["pixel_type"], "uint");
    assert_eq!(channels[1]["name"], "G");
    assert_eq!(channels[1]["pixel_type"], "float");
    assert_eq!(channels[1]["p_linear"], true);
    assert_eq!(channels[2]["name"], "R");
    assert_eq!(channels[2]["pixel_type"], "half");
    assert_eq!(channels[2]["x_sampling"], 1);
    assert_eq!(channels[2]["y_sampling"], 1);
    assert_eq!(header["compression"], "zip");
    assert_eq!(header["data_window"]["width"], 32);
    assert_eq!(header["data_window"]["height"], 17);
    assert_eq!(header["display_window"]["width"], 32);
    assert_eq!(header["line_order"], "increasing_y");
    assert_eq!(header["pixel_aspect_ratio"], 1.0);
    assert_eq!(header["screen_window"]["center_x"], 0.0);
    assert_eq!(header["screen_window"]["center_y"], 0.0);
    assert_eq!(header["screen_window"]["width"], 1.0);
    assert_eq!(header["frame"], 42);
    assert_eq!(header["owner"], "Alice");
    assert_eq!(header["comments"], "hello exr");
    assert_eq!(
        header["custom_attributes"]["custom.str"]["value"],
        "custom value"
    );
    assert_eq!(header["custom_attributes"]["custom.int"]["value"], 7);
    assert_eq!(header["custom_attributes"]["custom.float"]["value"], 1.5);
    assert_eq!(header["custom_attributes"]["custom.v2i"]["value"]["x"], 3);
    assert_eq!(
        header["custom_attributes"]["custom.unknown"]["sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    let tables = value["offset_tables"].as_array().unwrap();
    assert_eq!(tables.len(), 1);
    // zip compresses 16 scanlines per block: ceil(17 / 16) == 2 entries.
    assert_eq!(tables[0]["entries"], 2);
    assert_eq!(tables[0]["entries_read"], 2);
    assert_eq!(tables[0]["truncated"], false);
    assert_eq!(tables[0]["monotonic"], true);
    assert_eq!(tables[0]["within_bounds"], true);
    assert_eq!(
        tables[0]["min_offset"].as_u64().unwrap() + 1,
        tables[0]["max_offset"].as_u64().unwrap()
    );
    assert_eq!(parse_exr(&bytes).unwrap(), value);
}

#[test]
fn parses_tiled_and_multipart_deep_headers() {
    let tiled = build_tiled_exr(32, 16, 16, 16);
    let value = parse_exr(&tiled).unwrap();
    assert_eq!(value["flags"]["tiled"], true);
    assert_eq!(value["headers"][0]["tiles"]["x_size"], 16);
    assert_eq!(value["headers"][0]["tiles"]["y_size"], 16);
    assert_eq!(value["headers"][0]["tiles"]["level_mode_name"], "one_level");
    assert_eq!(value["offset_tables"][0]["entries"], 2);
    assert_eq!(value["offset_tables"][0]["entries_read"], 2);

    let multipart = build_multipart_exr(&[("partA", "scanlineimage"), ("partB", "tiledimage")]);
    let value = parse_exr(&multipart).unwrap();
    assert_eq!(value["flags"]["multipart"], true);
    assert_eq!(value["flags"]["deep"], true);
    assert_eq!(value["part_count"], 2);
    assert_eq!(value["headers"][0]["part_name"], "partA");
    assert_eq!(value["headers"][0]["part_type"], "scanlineimage");
    assert_eq!(value["headers"][0]["chunk_count"], 1);
    assert_eq!(value["headers"][1]["part_name"], "partB");
    let tables = value["offset_tables"].as_array().unwrap();
    assert_eq!(tables.len(), 2);
    assert_eq!(tables[0]["entries"], 1);
    assert_eq!(tables[1]["entries"], 1);
    assert_eq!(tables[1]["within_bounds"], true);
}

#[test]
fn parses_mipmap_tile_hint_and_all_channel_types() {
    let channels = [("A", 0, 0u8, 2, 2), ("B", 1, 1, 1, 1), ("C", 2, 0, 1, 1)];
    let mut attrs = base_header_attributes(8, 8, 0, &channels);
    attrs.push(("tiles", "tiledesc", tiledesc(8, 8, 1)));
    let header = encode_header(&attrs);
    let mut out = Vec::new();
    out.extend_from_slice(&EXR_MAGIC.to_le_bytes());
    out.extend_from_slice(&(EXR_VERSION | FLAG_TILED).to_le_bytes());
    out.extend_from_slice(&header);
    // One tile per mip level: levels for 8x8 are 4.
    let table_start = out.len();
    let entries = 4usize;
    let chunk_start = table_start + entries * 8;
    for index in 0..entries {
        out.extend_from_slice(&(chunk_start as u64 + index as u64).to_le_bytes());
    }
    out.extend_from_slice(b"mip-data");
    let value = parse_exr(&out).unwrap();
    assert_eq!(value["headers"][0]["channels"][0]["name"], "A");
    assert_eq!(value["headers"][0]["channels"][0]["x_sampling"], 2);
    assert_eq!(value["offset_tables"][0]["entries"], 4);
    assert_eq!(value["offset_tables"][0]["entries_read"], 4);
}

#[test]
fn exr_rejects_malformed_inputs() {
    assert!(parse_exr(&[]).is_err());
    assert!(parse_exr(&[0u8; 8]).is_err());

    let valid = build_scanline_exr(4, 4, 0, &[]);
    assert!(parse_exr(&valid[..valid.len() - 40]).is_err());

    let mut bad_magic = valid.clone();
    bad_magic[0] ^= 0xff;
    assert!(parse_exr(&bad_magic).is_err());

    let mut bad_version = valid.clone();
    bad_version[4] = 1;
    assert!(parse_exr(&bad_version).is_err());

    let mut bad_flags = valid.clone();
    bad_flags[5] |= 0x80;
    assert!(parse_exr(&bad_flags).is_err());

    let mut duplicate_attribute = Vec::new();
    duplicate_attribute.extend_from_slice(&EXR_MAGIC.to_le_bytes());
    duplicate_attribute.extend_from_slice(&EXR_VERSION.to_le_bytes());
    attribute(&mut duplicate_attribute, "foo", "int", &1i32.to_le_bytes());
    attribute(&mut duplicate_attribute, "foo", "int", &2i32.to_le_bytes());
    duplicate_attribute.push(0);
    assert!(parse_exr(&duplicate_attribute).is_err());

    let mut negative_size = Vec::new();
    negative_size.extend_from_slice(&EXR_MAGIC.to_le_bytes());
    negative_size.extend_from_slice(&EXR_VERSION.to_le_bytes());
    negative_size.extend_from_slice(b"foo\0int\0");
    negative_size.extend_from_slice(&(-1i32).to_le_bytes());
    assert!(parse_exr(&negative_size).is_err());

    // Missing required attributes / invalid values.
    let build_with_attrs = |attrs: Vec<(&str, &str, Vec<u8>)>| -> Vec<u8> {
        let header = encode_header(&attrs);
        let mut out = Vec::new();
        out.extend_from_slice(&EXR_MAGIC.to_le_bytes());
        out.extend_from_slice(&EXR_VERSION.to_le_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(b"x");
        out
    };
    let channels = [("R", 1, 0u8, 1, 1)];
    let attrs = base_header_attributes(1, 1, 0, &channels);
    let missing_channels = attrs
        .iter()
        .filter(|(name, _, _)| *name != "channels")
        .cloned()
        .collect();
    assert!(parse_exr(&build_with_attrs(missing_channels)).is_err());

    let mut bad_channels = attrs.clone();
    for (name, _, data) in &mut bad_channels {
        if *name == "channels" {
            *data = chlist(&[]);
        }
    }
    assert!(parse_exr(&build_with_attrs(bad_channels)).is_err());

    let mut bad_pixel_type = attrs.clone();
    for (name, _, data) in &mut bad_pixel_type {
        if *name == "channels" {
            *data = chlist(&[("R", 9, 0, 1, 1)]);
        }
    }
    assert!(parse_exr(&build_with_attrs(bad_pixel_type)).is_err());

    let mut bad_compression = attrs.clone();
    for (name, _, data) in &mut bad_compression {
        if *name == "compression" {
            *data = vec![99];
        }
    }
    assert!(parse_exr(&build_with_attrs(bad_compression)).is_err());

    let mut bad_window = attrs.clone();
    for (name, _, data) in &mut bad_window {
        if *name == "dataWindow" {
            *data = box2i(10, 0, 5, 5);
        }
    }
    assert!(parse_exr(&build_with_attrs(bad_window)).is_err());

    let mut bad_aspect = attrs.clone();
    for (name, _, data) in &mut bad_aspect {
        if *name == "pixelAspectRatio" {
            *data = (0.0f32).to_le_bytes().to_vec();
        }
    }
    assert!(parse_exr(&build_with_attrs(bad_aspect)).is_err());

    let mut bad_line_order = attrs.clone();
    for (name, _, data) in &mut bad_line_order {
        if *name == "lineOrder" {
            *data = vec![9];
        }
    }
    assert!(parse_exr(&build_with_attrs(bad_line_order)).is_err());

    let mut bad_tiles = attrs.clone();
    bad_tiles.push(("tiles", "tiledesc", tiledesc(16, 16, 7)));
    assert!(parse_exr(&build_with_attrs(bad_tiles)).is_err());

    // Truncate into the offset table (4 entries * 8 bytes + payload tail).
    let mut truncated_table = build_scanline_exr(4, 4, 0, &[]);
    let len = truncated_table.len();
    truncated_table.truncate(len - 40);
    assert!(parse_exr(&truncated_table).is_err());
}
