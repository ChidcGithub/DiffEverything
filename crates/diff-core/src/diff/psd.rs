//! Bounded Adobe Photoshop PSD/PSB parser.
//!
//! Parses the file header, color mode data, image resources, layer/mask
//! section (per-layer bounds, channels, blend/opacity/visibility, names,
//! section dividers) and summarizes compressed pixel payloads with SHA-256
//! digests without allocating or decompressing them.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const MAX_PSD_LAYERS: usize = 2048;
const MAX_PSD_RESOURCES: usize = 512;
const MAX_PSD_CHANNELS: usize = 56;
const MAX_PSD_TAGGED_KEYS: usize = 64;
const MAX_PSD_LAYER_ITERATIONS: usize = 200_000;

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "PSD offset overflow".to_string())?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| "truncated PSD data".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn skip(&mut self, len: usize) -> Result<(), String> {
        self.take(len).map(|_| ())
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, String> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn i16(&mut self) -> Result<i16, String> {
        let bytes = self.take(2)?;
        Ok(i16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn i32(&mut self) -> Result<i32, String> {
        let bytes = self.take(4)?;
        Ok(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, String> {
        let bytes = self.take(8)?;
        Ok(u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn length(&mut self, version: u16) -> Result<usize, String> {
        let raw = if version == 2 {
            self.u64()?
        } else {
            u64::from(self.u32()?)
        };
        usize::try_from(raw).map_err(|_| "PSD section length exceeds address space".to_string())
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

fn decode_fourcc(bytes: &[u8]) -> String {
    let mut output = String::new();
    for &byte in bytes.iter().take(4) {
        if (0x20..=0x7e).contains(&byte) {
            output.push(char::from(byte));
        } else {
            output.push('?');
        }
    }
    output
}

fn color_mode_name(code: u16) -> &'static str {
    match code {
        0 => "bitmap",
        1 => "grayscale",
        2 => "indexed",
        3 => "rgb",
        4 => "cmyk",
        7 => "multichannel",
        8 => "duotone",
        9 => "lab",
        _ => "unknown",
    }
}

fn compression_name(code: u16) -> &'static str {
    match code {
        0 => "raw",
        1 => "rle",
        2 => "zip",
        3 => "zip_prediction",
        _ => "unknown",
    }
}

fn resource_label(id: u16) -> Option<&'static str> {
    match id {
        1005 => Some("resolution_info"),
        1024 => Some("iptc"),
        1028 => Some("layer_state"),
        1039 => Some("icc_profile"),
        1045 => Some("alpha_names_unicode"),
        1053 => Some("alpha_identifiers"),
        1057 => Some("caption_digest"),
        1058 => Some("exif"),
        1060 => Some("xmp"),
        1064 => Some("print_scale"),
        1069 => Some("layer_selection_ids"),
        1075 => Some("layer_groups"),
        1076 => Some("layer_group_names"),
        1080 => Some("lightroom_workflow"),
        1082 => Some("print_information"),
        1083 => Some("print_style"),
        1084 => Some("print_flags"),
        1085 => Some("path_selection_state"),
        1086 => Some("path_info"),
        1087 => Some("path_names"),
        1088 => Some("path_selection"),
        2000 => Some("plug_in_resource"),
        2999 => Some("image_resource_id"),
        _ => None,
    }
}

fn section_type_name(kind: u32) -> &'static str {
    match kind {
        0 => "other",
        1 => "open_folder",
        2 => "closed_folder",
        3 => "bounding_section_divider",
        _ => "unknown",
    }
}

fn parse_pascal_string(cursor: &mut Cursor<'_>, padding: usize) -> Result<String, String> {
    let start = cursor.pos;
    let length = usize::from(cursor.u8()?);
    let bytes = cursor.take(length)?;
    let consumed = cursor.pos.saturating_sub(start);
    let remainder = consumed % padding;
    if remainder != 0 {
        cursor.skip(padding - remainder)?;
    }
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn decode_utf16be(data: &[u8]) -> Option<String> {
    if data.len() < 4 {
        return None;
    }
    let count = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    if count > 4096 {
        return None;
    }
    let bytes = data.get(4..4usize.checked_add(count.checked_mul(2)?)?)?;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn is_psb_big_tag(key: &str) -> bool {
    matches!(
        key,
        "LMsk"
            | "Lr16"
            | "Lr32"
            | "Layr"
            | "Mt16"
            | "Mt32"
            | "Mtrn"
            | "Alph"
            | "FMsk"
            | "lnk2"
            | "lnk3"
            | "lnkE"
            | "FEid"
            | "FXid"
            | "PxSD"
            | "PthN"
    )
}

struct PsdResource {
    id: u16,
    name: String,
    label: Option<&'static str>,
    size: usize,
    sha256: String,
}

struct ParsedResources {
    resources: Vec<PsdResource>,
    count: usize,
    truncated: bool,
    resolution: Option<Value>,
}

fn parse_resolution_info(data: &[u8]) -> Option<Value> {
    if data.len() < 16 {
        return None;
    }
    let h_res = f64::from(u32::from_be_bytes([data[0], data[1], data[2], data[3]])) / 65_536.0;
    let h_res_unit = u16::from_be_bytes([data[4], data[5]]);
    let width_unit = u16::from_be_bytes([data[6], data[7]]);
    let v_res = f64::from(u32::from_be_bytes([data[8], data[9], data[10], data[11]])) / 65_536.0;
    let v_res_unit = u16::from_be_bytes([data[12], data[13]]);
    let height_unit = u16::from_be_bytes([data[14], data[15]]);
    if !h_res.is_finite() || !v_res.is_finite() {
        return None;
    }
    Some(json!({
        "horizontal": h_res,
        "horizontal_unit": h_res_unit,
        "width_unit": width_unit,
        "vertical": v_res,
        "vertical_unit": v_res_unit,
        "height_unit": height_unit,
    }))
}

fn parse_resources(section: &[u8]) -> Result<ParsedResources, String> {
    let mut cursor = Cursor::new(section);
    let mut resources = Vec::new();
    let mut total = 0usize;
    let mut truncated = false;
    let mut resolution: Option<Value> = None;
    while cursor.remaining() > 0 {
        if cursor.remaining() < 12 {
            if cursor.data[cursor.pos..].iter().all(|byte| *byte == 0) {
                break;
            }
            return Err("truncated PSD image resource block".to_string());
        }
        let signature = cursor.take(4)?;
        if signature != b"8BIM" {
            return Err("invalid PSD image resource signature".to_string());
        }
        let id = cursor.u16()?;
        let name = parse_pascal_string(&mut cursor, 2)?;
        let size = cursor.u32()? as usize;
        let data = cursor.take(size)?;
        if size % 2 == 1 {
            cursor.skip(1)?;
        }
        let label = resource_label(id);
        let parsed_resolution = if id == 1005 {
            parse_resolution_info(data)
        } else {
            None
        };
        if parsed_resolution.is_some() {
            resolution = parsed_resolution;
        }
        total = total.saturating_add(1);
        if resources.len() < MAX_PSD_RESOURCES {
            resources.push(PsdResource {
                id,
                name,
                label,
                size,
                sha256: sha256_hex(data),
            });
        } else {
            truncated = true;
        }
    }
    resources.sort_by(|left, right| {
        left.id
            .cmp(&right.id)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.sha256.cmp(&right.sha256))
            .then_with(|| left.size.cmp(&right.size))
    });
    Ok(ParsedResources {
        resources,
        count: total,
        truncated,
        resolution,
    })
}

struct PsdChannel {
    id: i16,
    length: u64,
    compression: Option<u16>,
    sha256: Option<String>,
}

struct PsdLayer {
    name: String,
    bounds: (i32, i32, i32, i32),
    channels: Vec<PsdChannel>,
    blend_mode: String,
    opacity: u8,
    clipping: u8,
    flags: u8,
    visible: bool,
    mask_data_length: usize,
    blending_ranges_length: usize,
    section_type: Option<u32>,
    section_type_name: Option<&'static str>,
    layer_id: Option<u32>,
    additional_keys: Vec<String>,
    pixel_sha256: String,
}

fn parse_tagged_blocks(
    cursor: &mut Cursor<'_>,
    version: u16,
    layer: &mut PsdLayer,
) -> Result<(), String> {
    let mut steps = 0usize;
    while cursor.remaining() >= 8 {
        steps += 1;
        if steps > MAX_PSD_LAYER_ITERATIONS {
            return Err("PSD tagged block limit exceeded".to_string());
        }
        let start = cursor.pos;
        let signature = cursor.take(4)?;
        if signature != b"8BIM" && signature != b"8B64" {
            // Tolerate trailing zero padding (extra data is padded).
            if cursor.data[start..].iter().all(|byte| *byte == 0) {
                cursor.pos = cursor.data.len();
            }
            break;
        }
        let key_bytes = cursor.take(4)?;
        let key = decode_fourcc(key_bytes);
        if layer.additional_keys.len() < MAX_PSD_TAGGED_KEYS
            && !layer.additional_keys.contains(&key)
        {
            layer.additional_keys.push(key.clone());
        }
        let length = if version == 2 && is_psb_big_tag(&key) {
            usize::try_from(cursor.u64()?)
                .map_err(|_| "PSD tagged block length exceeds address space".to_string())?
        } else {
            cursor.u32()? as usize
        };
        let data = cursor.take(length)?;
        match key.as_str() {
            "luni" => {
                if data.len() >= 4
                    && let Some(name) = decode_utf16be(data)
                {
                    layer.name = name;
                }
            }
            "lsct" | "lsdk" => {
                if data.len() >= 4 {
                    let kind = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                    layer.section_type = Some(kind);
                    layer.section_type_name = Some(section_type_name(kind));
                }
            }
            "lyid" if data.len() >= 4 => {
                layer.layer_id = Some(u32::from_be_bytes([data[0], data[1], data[2], data[3]]));
            }
            _ => {}
        }
    }
    if cursor.remaining() > 0 && !cursor.data[cursor.pos..].iter().all(|byte| *byte == 0) {
        return Err("trailing bytes in PSD layer extra data".to_string());
    }
    Ok(())
}

fn parse_layer_record(
    cursor: &mut Cursor<'_>,
    version: u16,
    steps: &mut usize,
) -> Result<PsdLayer, String> {
    *steps += 1;
    if *steps > MAX_PSD_LAYER_ITERATIONS {
        return Err("PSD layer parsing limit exceeded".to_string());
    }
    let top = cursor.i32()?;
    let left = cursor.i32()?;
    let bottom = cursor.i32()?;
    let right = cursor.i32()?;
    let width = i64::from(right) - i64::from(left);
    let height = i64::from(bottom) - i64::from(top);
    if width < 0 || height < 0 || width > i64::from(i32::MAX) || height > i64::from(i32::MAX) {
        return Err("invalid PSD layer bounds".to_string());
    }
    let channel_count = usize::from(cursor.u16()?);
    if channel_count == 0 || channel_count > MAX_PSD_CHANNELS {
        return Err("invalid PSD layer channel count".to_string());
    }
    let mut channels = Vec::with_capacity(channel_count);
    for _ in 0..channel_count {
        let id = cursor.i16()?;
        let length = if version == 2 {
            cursor.u64()?
        } else {
            u64::from(cursor.u32()?)
        };
        channels.push(PsdChannel {
            id,
            length,
            compression: None,
            sha256: None,
        });
    }
    let signature = cursor.take(4)?;
    if signature != b"8BIM" {
        return Err("invalid PSD layer blend mode signature".to_string());
    }
    let blend_key = cursor.take(4)?;
    let blend_mode = decode_fourcc(blend_key).trim_end().to_string();
    let opacity = cursor.u8()?;
    let clipping = cursor.u8()?;
    let flags = cursor.u8()?;
    let _filler = cursor.u8()?;
    let extra_length = cursor.u32()? as usize;
    let extra = cursor.take(extra_length)?;
    let mut extra_cursor = Cursor::new(extra);
    let mask_data_length = extra_cursor.u32()? as usize;
    extra_cursor.skip(mask_data_length)?;
    let blending_ranges_length = extra_cursor.u32()? as usize;
    extra_cursor.skip(blending_ranges_length)?;
    let name = parse_pascal_string(&mut extra_cursor, 4)?;
    let mut layer = PsdLayer {
        name,
        bounds: (top, left, bottom, right),
        channels,
        blend_mode,
        opacity,
        clipping,
        flags,
        visible: flags & 0x02 == 0,
        mask_data_length,
        blending_ranges_length,
        section_type: None,
        section_type_name: None,
        layer_id: None,
        additional_keys: Vec::new(),
        pixel_sha256: String::new(),
    };
    parse_tagged_blocks(&mut extra_cursor, version, &mut layer)?;
    Ok(layer)
}

fn parse_layer_info(section: &[u8], version: u16) -> Result<(usize, bool, Vec<PsdLayer>), String> {
    let mut cursor = Cursor::new(section);
    if cursor.remaining() < 2 {
        return Err("truncated PSD layer count".to_string());
    }
    let raw_count = cursor.i16()?;
    let merged_alpha = raw_count < 0;
    let layer_count = usize::from(raw_count.unsigned_abs());
    if layer_count > MAX_PSD_LAYERS {
        return Err(format!(
            "PSD layer count {layer_count} exceeds parsing limit {MAX_PSD_LAYERS}"
        ));
    }
    let mut layers = Vec::with_capacity(layer_count);
    let mut steps = 0usize;
    for _ in 0..layer_count {
        layers.push(parse_layer_record(&mut cursor, version, &mut steps)?);
    }
    for layer in &mut layers {
        let mut layer_hasher = Sha256::new();
        for channel in &mut layer.channels {
            if channel.length == 0 {
                continue;
            }
            if channel.length == 1 {
                let byte = cursor.take(1)?;
                layer_hasher.update(byte);
                channel.sha256 = Some(sha256_hex(byte));
                continue;
            }
            let len = usize::try_from(channel.length)
                .map_err(|_| "PSD channel length exceeds address space".to_string())?;
            let data = cursor.take(len)?;
            let compression = u16::from_be_bytes([data[0], data[1]]);
            channel.compression = Some(compression);
            channel.sha256 = Some(sha256_hex(data));
            layer_hasher.update(data);
        }
        layer.pixel_sha256 = {
            let digest = layer_hasher.finalize();
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let mut output = String::with_capacity(digest.len() * 2);
            for byte in digest {
                output.push(char::from(HEX[usize::from(byte >> 4)]));
                output.push(char::from(HEX[usize::from(byte & 0x0f)]));
            }
            output
        };
    }
    Ok((layer_count, merged_alpha, layers))
}

/// Parse a PSD or PSB file into a deterministic semantic model.
pub fn parse_psd(bytes: &[u8]) -> Result<Value, String> {
    let mut cursor = Cursor::new(bytes);
    let signature = cursor.take(4)?;
    if signature != b"8BPS" {
        return Err("invalid PSD signature".to_string());
    }
    let version = cursor.u16()?;
    if version != 1 && version != 2 {
        return Err(format!("invalid PSD version {version}"));
    }
    let reserved = cursor.take(6)?;
    if reserved.iter().any(|byte| *byte != 0) {
        return Err("PSD reserved bytes are non-zero".to_string());
    }
    let channels = cursor.u16()?;
    if channels == 0 || channels > MAX_PSD_CHANNELS as u16 {
        return Err("invalid PSD channel count".to_string());
    }
    let height = cursor.u32()?;
    let width = cursor.u32()?;
    let dimension_limit = if version == 2 { 300_000 } else { 30_000 };
    if width == 0 || height == 0 || width > dimension_limit || height > dimension_limit {
        return Err("invalid PSD dimensions".to_string());
    }
    let depth = cursor.u16()?;
    if !matches!(depth, 1 | 8 | 16 | 32) {
        return Err(format!("invalid PSD bit depth {depth}"));
    }
    let color_mode = cursor.u16()?;
    if color_mode > 9 {
        return Err(format!("invalid PSD color mode {color_mode}"));
    }

    let color_mode_length = cursor.u32()? as usize;
    let color_mode_data = cursor.take(color_mode_length)?;
    let mut color_map = Map::new();
    color_map.insert("code".to_string(), Value::from(color_mode));
    color_map.insert(
        "name".to_string(),
        Value::String(color_mode_name(color_mode).to_string()),
    );
    if !color_mode_data.is_empty() {
        color_map.insert("data_length".to_string(), Value::from(color_mode_length));
        color_map.insert(
            "data_sha256".to_string(),
            Value::String(sha256_hex(color_mode_data)),
        );
    }

    let resource_length = cursor.u32()? as usize;
    let resource_section = cursor.take(resource_length)?;
    let ParsedResources {
        resources,
        count: resource_count,
        truncated: resources_truncated,
        resolution,
    } = parse_resources(resource_section)?;

    let layer_mask_length = cursor.length(version)?;
    let layer_mask_section = cursor.take(layer_mask_length)?;
    let mut layer_count: usize = 0;
    let mut merged_alpha = false;
    let mut layers: Vec<PsdLayer> = Vec::new();
    if !layer_mask_section.is_empty() {
        let mut layer_mask_cursor = Cursor::new(layer_mask_section);
        let length_bytes = if version == 2 { 8 } else { 4 };
        if layer_mask_cursor.remaining() < length_bytes {
            return Err("truncated PSD layer info length".to_string());
        }
        let layer_info_length = layer_mask_cursor.length(version)?;
        let layer_info_section = layer_mask_cursor.take(layer_info_length)?;
        if !layer_info_section.is_empty() {
            let (count, alpha, parsed) = parse_layer_info(layer_info_section, version)?;
            layer_count = count;
            merged_alpha = alpha;
            layers = parsed;
        }
    }

    let pixel_section = cursor.take(cursor.remaining())?;
    if pixel_section.len() < 2 {
        return Err("truncated PSD image data section".to_string());
    }
    let merged_compression = u16::from_be_bytes([pixel_section[0], pixel_section[1]]);
    if merged_compression > 3 {
        return Err(format!(
            "invalid PSD image data compression {merged_compression}"
        ));
    }
    let merged_data = &pixel_section[2..];

    let mut resources_json = Vec::with_capacity(resources.len());
    for resource in resources {
        let mut map = Map::new();
        map.insert("id".to_string(), Value::from(resource.id));
        map.insert("name".to_string(), Value::String(resource.name));
        if let Some(label) = resource.label {
            map.insert("label".to_string(), Value::String(label.to_string()));
        }
        map.insert("size".to_string(), Value::from(resource.size));
        map.insert("sha256".to_string(), Value::String(resource.sha256));
        resources_json.push(Value::Object(map));
    }

    let mut layers_json = Vec::with_capacity(layers.len());
    for layer in layers {
        let (top, left, bottom, right) = layer.bounds;
        let width = (i64::from(right) - i64::from(left)).max(0) as u32;
        let height = (i64::from(bottom) - i64::from(top)).max(0) as u32;
        let mut map = Map::new();
        map.insert("name".to_string(), Value::String(layer.name));
        map.insert(
            "bounds".to_string(),
            json!({
                "top": top,
                "left": left,
                "bottom": bottom,
                "right": right,
                "width": width,
                "height": height,
            }),
        );
        map.insert("blend_mode".to_string(), Value::String(layer.blend_mode));
        map.insert("opacity".to_string(), Value::from(layer.opacity));
        map.insert("clipping".to_string(), Value::from(layer.clipping));
        map.insert("flags".to_string(), Value::from(layer.flags));
        map.insert("visible".to_string(), Value::Bool(layer.visible));
        map.insert(
            "mask_data_length".to_string(),
            Value::from(layer.mask_data_length),
        );
        map.insert(
            "blending_ranges_length".to_string(),
            Value::from(layer.blending_ranges_length),
        );
        if let Some(section_type) = layer.section_type {
            map.insert("section_type".to_string(), Value::from(section_type));
        }
        if let Some(section_name) = layer.section_type_name {
            map.insert(
                "section_type_name".to_string(),
                Value::String(section_name.to_string()),
            );
        }
        if let Some(layer_id) = layer.layer_id {
            map.insert("layer_id".to_string(), Value::from(layer_id));
        }
        map.insert(
            "pixel_sha256".to_string(),
            Value::String(layer.pixel_sha256),
        );
        let channels_json = layer
            .channels
            .into_iter()
            .map(|channel| {
                let mut channel_map = Map::new();
                channel_map.insert("id".to_string(), Value::from(channel.id));
                channel_map.insert("length".to_string(), Value::from(channel.length));
                if let Some(compression) = channel.compression {
                    channel_map.insert("compression".to_string(), Value::from(compression));
                    channel_map.insert(
                        "compression_name".to_string(),
                        Value::String(compression_name(compression).to_string()),
                    );
                }
                if let Some(sha256) = channel.sha256 {
                    channel_map.insert("sha256".to_string(), Value::String(sha256));
                }
                Value::Object(channel_map)
            })
            .collect();
        map.insert("channels".to_string(), Value::Array(channels_json));
        if !layer.additional_keys.is_empty() {
            let mut keys = layer.additional_keys;
            keys.sort();
            keys.dedup();
            map.insert(
                "additional_info_keys".to_string(),
                Value::Array(keys.into_iter().map(Value::String).collect()),
            );
        }
        layers_json.push(Value::Object(map));
    }

    let mut root = Map::new();
    root.insert(
        "format".to_string(),
        Value::String(if version == 2 { "psb" } else { "psd" }.to_string()),
    );
    root.insert("version".to_string(), Value::from(version));
    root.insert("width".to_string(), Value::from(width));
    root.insert("height".to_string(), Value::from(height));
    root.insert("channels".to_string(), Value::from(channels));
    root.insert("depth".to_string(), Value::from(depth));
    root.insert("color_mode".to_string(), Value::Object(color_map));
    root.insert("resource_count".to_string(), Value::from(resource_count));
    root.insert("resources".to_string(), Value::Array(resources_json));
    if resources_truncated {
        root.insert("resources_truncated".to_string(), Value::Bool(true));
    }
    if let Some(resolution) = resolution {
        root.insert("resolution".to_string(), resolution);
    }
    root.insert("layer_count".to_string(), Value::from(layer_count));
    root.insert("merged_alpha".to_string(), Value::Bool(merged_alpha));
    root.insert("layers".to_string(), Value::Array(layers_json));
    root.insert(
        "merged_image".to_string(),
        json!({
            "compression": merged_compression,
            "compression_name": compression_name(merged_compression),
            "size": merged_data.len(),
            "sha256": sha256_hex(merged_data),
        }),
    );
    Ok(Value::Object(root))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/psd.rs"]
mod tests;
