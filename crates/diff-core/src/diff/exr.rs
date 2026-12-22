//! Bounded OpenEXR metadata parser.
//!
//! Validates the magic/version flags, parses multipart headers and their
//! typed attributes (channels, compression, data/display windows, line order,
//! pixel aspect, screen window, standard/custom attributes), and summarizes
//! chunk offset tables with caps. Pixel/chunk payloads are never decoded.

use serde_json::{Map, Number, Value, json};
use sha2::{Digest, Sha256};

const EXR_MAGIC: u32 = 20_000_630;
const EXR_VERSION: u32 = 2;
const FLAG_TILED: u32 = 0x0000_0200;
const FLAG_LONG_NAMES: u32 = 0x0000_0400;
const FLAG_NON_IMAGE: u32 = 0x0000_0800;
const FLAG_MULTIPART: u32 = 0x0000_1000;
const ALLOWED_FLAGS: u32 = FLAG_TILED | FLAG_LONG_NAMES | FLAG_NON_IMAGE | FLAG_MULTIPART;
const MAX_EXR_PARTS: usize = 64;
const MAX_EXR_ATTRIBUTES: usize = 1024;
const MAX_EXR_CHANNELS: usize = 1024;
const MAX_EXR_NAME: usize = 1024;
const MAX_EXR_TYPE: usize = 128;
const MAX_EXR_TEXT: usize = 4096;
const MAX_EXR_OFFSET_ENTRIES: u64 = 4096;

struct ExrCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ExrCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "EXR offset overflow".to_string())?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| "truncated EXR data".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn i32(&mut self) -> Result<i32, String> {
        let bytes = self.take(4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn cstring(&mut self, limit: usize, context: &str) -> Result<String, String> {
        let start = self.pos;
        let max_end = start
            .checked_add(limit)
            .ok_or_else(|| format!("{context}: offset overflow"))?
            .min(self.data.len());
        let mut cursor = start;
        while cursor < max_end && self.data[cursor] != 0 {
            cursor += 1;
        }
        if cursor >= max_end || self.data[cursor] != 0 {
            return Err(format!("{context}: missing string terminator"));
        }
        let bytes = self
            .data
            .get(start..cursor)
            .ok_or_else(|| format!("{context}: truncated string"))?;
        self.pos = cursor + 1;
        Ok(String::from_utf8_lossy(bytes).into_owned())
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

fn number_from_f64(value: f64) -> Value {
    Number::from_f64(value)
        .map(Value::Number)
        .unwrap_or_else(|| Value::String(format!("{value}")))
}

fn f32_value(value: f32) -> Value {
    if value.is_finite() {
        number_from_f64(f64::from(value))
    } else if value.is_nan() {
        Value::String("nan".to_string())
    } else if value.is_sign_negative() {
        Value::String("-inf".to_string())
    } else {
        Value::String("inf".to_string())
    }
}

fn i32_at(data: &[u8], offset: usize, context: &str) -> Result<i32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| format!("{context}: offset overflow"))?;
    let bytes = data
        .get(offset..end)
        .ok_or_else(|| format!("{context}: truncated data"))?;
    Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn u32_at(data: &[u8], offset: usize, context: &str) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| format!("{context}: offset overflow"))?;
    let bytes = data
        .get(offset..end)
        .ok_or_else(|| format!("{context}: truncated data"))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn f32_at(data: &[u8], offset: usize, context: &str) -> Result<f32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| format!("{context}: offset overflow"))?;
    let bytes = data
        .get(offset..end)
        .ok_or_else(|| format!("{context}: truncated data"))?;
    Ok(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn parse_box2i(data: &[u8], context: &str) -> Result<(Value, u32, u32), String> {
    if data.len() < 16 {
        return Err(format!("{context}: truncated box2i"));
    }
    let x_min = i32_at(data, 0, context)?;
    let y_min = i32_at(data, 4, context)?;
    let x_max = i32_at(data, 8, context)?;
    let y_max = i32_at(data, 12, context)?;
    let width = i64::from(x_max) - i64::from(x_min) + 1;
    let height = i64::from(y_max) - i64::from(y_min) + 1;
    if width <= 0 || height <= 0 || width > i64::from(u32::MAX) || height > i64::from(u32::MAX) {
        return Err(format!("{context}: invalid box dimensions"));
    }
    let width = width as u32;
    let height = height as u32;
    Ok((
        json!({
            "x_min": x_min,
            "y_min": y_min,
            "x_max": x_max,
            "y_max": y_max,
            "width": width,
            "height": height,
        }),
        width,
        height,
    ))
}

fn parse_box2f(data: &[u8], context: &str) -> Result<Value, String> {
    if data.len() < 16 {
        return Err(format!("{context}: truncated box2f"));
    }
    Ok(json!({
        "x_min": f32_value(f32_at(data, 0, context)?),
        "y_min": f32_value(f32_at(data, 4, context)?),
        "x_max": f32_value(f32_at(data, 8, context)?),
        "y_max": f32_value(f32_at(data, 12, context)?),
    }))
}

fn parse_v2i(data: &[u8], context: &str) -> Result<Value, String> {
    if data.len() < 8 {
        return Err(format!("{context}: truncated v2i"));
    }
    Ok(json!({
        "x": i32_at(data, 0, context)?,
        "y": i32_at(data, 4, context)?,
    }))
}

fn parse_v2f(data: &[u8], context: &str, keys: [&str; 2]) -> Result<Value, String> {
    if data.len() < 8 {
        return Err(format!("{context}: truncated v2f"));
    }
    let mut map = Map::new();
    map.insert(keys[0].to_string(), f32_value(f32_at(data, 0, context)?));
    map.insert(keys[1].to_string(), f32_value(f32_at(data, 4, context)?));
    Ok(Value::Object(map))
}

fn parse_v3f(data: &[u8], context: &str) -> Result<Value, String> {
    if data.len() < 12 {
        return Err(format!("{context}: truncated v3f"));
    }
    Ok(json!([
        f32_value(f32_at(data, 0, context)?),
        f32_value(f32_at(data, 4, context)?),
        f32_value(f32_at(data, 8, context)?),
    ]))
}

fn parse_chlist(data: &[u8]) -> Result<Vec<Value>, String> {
    let mut cursor = ExrCursor::new(data);
    let mut channels = Vec::new();
    loop {
        if cursor.remaining() == 0 {
            return Err("EXR chlist is missing its terminator".to_string());
        }
        if cursor.peek() == Some(0) {
            cursor.u8()?;
            break;
        }
        if channels.len() >= MAX_EXR_CHANNELS {
            return Err("EXR channel count exceeds parsing limit".to_string());
        }
        let name = cursor.cstring(MAX_EXR_NAME, "EXR channel name")?;
        let pixel_type_code = cursor.i32()?;
        let pixel_type = match pixel_type_code {
            0 => "uint",
            1 => "half",
            2 => "float",
            other => {
                return Err(format!("unsupported EXR channel pixel type {other}"));
            }
        };
        let p_linear = cursor.u8()?;
        cursor.take(3)?;
        let x_sampling = cursor.i32()?;
        let y_sampling = cursor.i32()?;
        if x_sampling <= 0 || y_sampling <= 0 {
            return Err("invalid EXR channel sampling".to_string());
        }
        let mut map = Map::new();
        map.insert("name".to_string(), Value::String(name));
        map.insert(
            "pixel_type".to_string(),
            Value::String(pixel_type.to_string()),
        );
        map.insert("p_linear".to_string(), Value::Bool(p_linear != 0));
        map.insert("x_sampling".to_string(), Value::from(x_sampling));
        map.insert("y_sampling".to_string(), Value::from(y_sampling));
        channels.push(Value::Object(map));
    }
    if cursor.remaining() != 0 && !cursor.data[cursor.pos..].iter().all(|byte| *byte == 0) {
        return Err("trailing bytes in EXR channels attribute".to_string());
    }
    channels.sort_by(|left, right| {
        let left_name = left.get("name").and_then(Value::as_str).unwrap_or("");
        let right_name = right.get("name").and_then(Value::as_str).unwrap_or("");
        left_name.cmp(right_name)
    });
    Ok(channels)
}

fn compression_name(code: u8) -> Option<&'static str> {
    Some(match code {
        0 => "none",
        1 => "rle",
        2 => "zips",
        3 => "zip",
        4 => "piz",
        5 => "pxr24",
        6 => "b44",
        7 => "b44a",
        8 => "dwaa",
        9 => "dwab",
        _ => return None,
    })
}

fn lines_per_block(code: u8) -> u64 {
    match code {
        3 | 5 => 16,
        4 | 6 | 7 | 8 => 32,
        9 => 256,
        _ => 1,
    }
}

fn line_order_name(code: u8) -> Option<&'static str> {
    Some(match code {
        0 => "increasing_y",
        1 => "decreasing_y",
        2 => "random_y",
        _ => return None,
    })
}

fn parse_tiledesc(data: &[u8]) -> Result<(Value, u32, u32, u8), String> {
    if data.len() < 9 {
        return Err("truncated EXR tiledesc attribute".to_string());
    }
    let x_size = u32_at(data, 0, "EXR tiledesc")?;
    let y_size = u32_at(data, 4, "EXR tiledesc")?;
    if x_size == 0 || y_size == 0 {
        return Err("invalid EXR tile dimensions".to_string());
    }
    let mode = data[8] & 0x0f;
    let mode_name = match mode {
        0 => "one_level",
        1 => "mipmap",
        2 => "ripmap",
        _ => return Err(format!("invalid EXR tile level mode {mode}")),
    };
    Ok((
        json!({
            "x_size": x_size,
            "y_size": y_size,
            "level_mode": mode,
            "level_mode_name": mode_name,
        }),
        x_size,
        y_size,
        mode,
    ))
}

fn parse_string_value(data: &[u8]) -> Value {
    if data.len() > MAX_EXR_TEXT {
        return Value::String(format!(
            "sha256:{} ({} bytes)",
            sha256_hex(data),
            data.len()
        ));
    }
    Value::String(String::from_utf8_lossy(data).into_owned())
}

fn parse_generic_attribute(typ: &str, data: &[u8]) -> Result<Option<Value>, String> {
    Ok(match typ {
        "string" => Some(parse_string_value(data)),
        "int" => {
            if data.len() < 4 {
                return Err("truncated EXR int attribute".to_string());
            }
            Some(Value::from(i32_at(data, 0, "EXR int attribute")?))
        }
        "float" => {
            if data.len() < 4 {
                return Err("truncated EXR float attribute".to_string());
            }
            Some(f32_value(f32_at(data, 0, "EXR float attribute")?))
        }
        "double" => {
            if data.len() < 8 {
                return Err("truncated EXR double attribute".to_string());
            }
            let bytes = &data[..8];
            let value = f64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            Some(number_from_f64(value))
        }
        "v2i" => Some(parse_v2i(data, "EXR v2i attribute")?),
        "v2f" => Some(parse_v2f(data, "EXR v2f attribute", ["x", "y"])?),
        "v3f" => Some(parse_v3f(data, "EXR v3f attribute")?),
        "box2i" => Some(parse_box2i(data, "EXR box2i attribute")?.0),
        "box2f" => Some(parse_box2f(data, "EXR box2f attribute")?),
        "tiledesc" => Some(parse_tiledesc(data)?.0),
        "chlist" => Some(Value::Array(parse_chlist(data)?)),
        "compression" => {
            if data.len() != 1 {
                return Err("invalid EXR compression attribute size".to_string());
            }
            let name = compression_name(data[0])
                .ok_or_else(|| format!("invalid EXR compression code {}", data[0]))?;
            Some(Value::String(name.to_string()))
        }
        "lineOrder" => {
            if data.len() != 1 {
                return Err("invalid EXR lineOrder attribute size".to_string());
            }
            let name = line_order_name(data[0])
                .ok_or_else(|| format!("invalid EXR lineOrder code {}", data[0]))?;
            Some(Value::String(name.to_string()))
        }
        _ => None,
    })
}

struct ExrHeader {
    map: Map<String, Value>,
    compression_code: u8,
    width: u32,
    height: u32,
    tiles: Option<(u32, u32, u8)>,
    chunk_count: Option<u64>,
}

fn parse_exr_header(cursor: &mut ExrCursor<'_>) -> Result<ExrHeader, String> {
    let mut map = Map::new();
    let mut custom = Map::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut channels: Option<Vec<Value>> = None;
    let mut compression_code: Option<u8> = None;
    let mut data_window: Option<(Value, u32, u32)> = None;
    let mut display_window: Option<Value> = None;
    let mut line_order: Option<String> = None;
    let mut pixel_aspect: Option<Value> = None;
    let mut screen_center: Option<Value> = None;
    let mut screen_width: Option<Value> = None;
    let mut tiles: Option<(u32, u32, u8)> = None;
    let mut chunk_count: Option<u64> = None;
    let mut attribute_count = 0usize;

    loop {
        if cursor.remaining() == 0 {
            return Err("truncated EXR header: missing terminator".to_string());
        }
        if cursor.peek() == Some(0) {
            cursor.u8()?;
            break;
        }
        attribute_count += 1;
        if attribute_count > MAX_EXR_ATTRIBUTES {
            return Err("EXR attribute count exceeds parsing limit".to_string());
        }
        let name = cursor.cstring(MAX_EXR_NAME, "EXR attribute name")?;
        let typ = cursor.cstring(MAX_EXR_TYPE, "EXR attribute type")?;
        if typ.is_empty() {
            return Err("EXR attribute has an empty type".to_string());
        }
        let size = cursor.i32()?;
        if size < 0 {
            return Err("EXR attribute has a negative size".to_string());
        }
        let data = cursor.take(size as usize)?;
        if !seen.insert(name.clone()) {
            return Err(format!("duplicate EXR attribute '{name}'"));
        }
        match name.as_str() {
            "channels" => {
                if typ != "chlist" {
                    return Err(format!("EXR channels attribute has type '{typ}'"));
                }
                channels = Some(parse_chlist(data)?);
            }
            "compression" => {
                if typ != "compression" || data.len() != 1 {
                    return Err("invalid EXR compression attribute".to_string());
                }
                let name = compression_name(data[0])
                    .ok_or_else(|| format!("invalid EXR compression code {}", data[0]))?;
                compression_code = Some(data[0]);
                map.insert("compression".to_string(), Value::String(name.to_string()));
            }
            "dataWindow" => {
                if typ != "box2i" {
                    return Err(format!("EXR dataWindow attribute has type '{typ}'"));
                }
                data_window = Some(parse_box2i(data, "EXR dataWindow")?);
            }
            "displayWindow" => {
                if typ != "box2i" {
                    return Err(format!("EXR displayWindow attribute has type '{typ}'"));
                }
                display_window = Some(parse_box2i(data, "EXR displayWindow")?.0);
            }
            "lineOrder" => {
                if typ != "lineOrder" || data.len() != 1 {
                    return Err("invalid EXR lineOrder attribute".to_string());
                }
                let order = line_order_name(data[0])
                    .ok_or_else(|| format!("invalid EXR lineOrder code {}", data[0]))?;
                line_order = Some(order.to_string());
            }
            "pixelAspectRatio" => {
                if typ != "float" || data.len() < 4 {
                    return Err("invalid EXR pixelAspectRatio attribute".to_string());
                }
                let ratio = f32_at(data, 0, "EXR pixelAspectRatio")?;
                if !ratio.is_finite() || ratio <= 0.0 {
                    return Err("EXR pixelAspectRatio must be positive and finite".to_string());
                }
                pixel_aspect = Some(number_from_f64(f64::from(ratio)));
            }
            "screenWindowCenter" => {
                if typ != "v2f" {
                    return Err(format!("EXR screenWindowCenter has type '{typ}'"));
                }
                screen_center = Some(parse_v2f(data, "EXR screenWindowCenter", ["x", "y"])?);
            }
            "screenWindowWidth" => {
                if typ != "float" || data.len() < 4 {
                    return Err("invalid EXR screenWindowWidth attribute".to_string());
                }
                let width = f32_at(data, 0, "EXR screenWindowWidth")?;
                if !width.is_finite() || width <= 0.0 {
                    return Err("EXR screenWindowWidth must be positive and finite".to_string());
                }
                screen_width = Some(number_from_f64(f64::from(width)));
            }
            "tiles" => {
                if typ != "tiledesc" {
                    return Err(format!("EXR tiles attribute has type '{typ}'"));
                }
                let (value, x_size, y_size, mode) = parse_tiledesc(data)?;
                map.insert("tiles".to_string(), value);
                tiles = Some((x_size, y_size, mode));
            }
            "frame" | "owner" | "comments" => {
                let parsed = parse_generic_attribute(&typ, data)?.unwrap_or_else(|| {
                    json!({
                        "type": typ,
                        "size": data.len(),
                        "sha256": sha256_hex(data),
                    })
                });
                map.insert(name, parsed);
            }
            "name" if typ == "string" => {
                map.insert("part_name".to_string(), parse_string_value(data));
            }
            "type" if typ == "string" => {
                map.insert("part_type".to_string(), parse_string_value(data));
            }
            "version" if typ == "int" && data.len() >= 4 => {
                map.insert(
                    "part_version".to_string(),
                    Value::from(i32_at(data, 0, "EXR version")?),
                );
            }
            "chunkCount" if typ == "int" && data.len() >= 4 => {
                let count = i32_at(data, 0, "EXR chunkCount")?;
                if count < 0 {
                    return Err("EXR chunkCount must be non-negative".to_string());
                }
                chunk_count = Some(u64::from(count as u32));
                map.insert("chunk_count".to_string(), Value::from(count));
            }
            _ => {
                let mut entry = Map::new();
                entry.insert("type".to_string(), Value::String(typ.clone()));
                entry.insert("size".to_string(), Value::from(data.len()));
                match parse_generic_attribute(&typ, data)? {
                    Some(value) => {
                        entry.insert("value".to_string(), value);
                    }
                    None => {
                        entry.insert("sha256".to_string(), Value::String(sha256_hex(data)));
                    }
                }
                custom.insert(name, Value::Object(entry));
            }
        }
    }

    let channels = channels.ok_or_else(|| "EXR header is missing channels".to_string())?;
    if channels.is_empty() {
        return Err("EXR header has no channels".to_string());
    }
    let compression_code =
        compression_code.ok_or_else(|| "EXR header is missing compression".to_string())?;
    let (data_window_value, width, height) =
        data_window.ok_or_else(|| "EXR header is missing dataWindow".to_string())?;

    map.insert("channels".to_string(), Value::Array(channels));
    map.insert("data_window".to_string(), data_window_value);
    if let Some(display_window) = display_window {
        map.insert("display_window".to_string(), display_window);
    }
    if let Some(line_order) = line_order {
        map.insert("line_order".to_string(), Value::String(line_order));
    }
    if let Some(pixel_aspect) = pixel_aspect {
        map.insert("pixel_aspect_ratio".to_string(), pixel_aspect);
    }
    if screen_center.is_some() || screen_width.is_some() {
        let mut screen = Map::new();
        if let Some(center) = screen_center
            && let Some(center_map) = center.as_object()
        {
            for (key, value) in center_map {
                screen.insert(format!("center_{key}"), value.clone());
            }
        }
        if let Some(width) = screen_width {
            screen.insert("width".to_string(), width);
        }
        map.insert("screen_window".to_string(), Value::Object(screen));
    }
    if !custom.is_empty() {
        map.insert("custom_attributes".to_string(), Value::Object(custom));
    }
    Ok(ExrHeader {
        map,
        compression_code,
        width,
        height,
        tiles,
        chunk_count,
    })
}

fn compute_expected_chunks(header: &ExrHeader, tiled_flag: bool) -> u64 {
    if let Some(chunk_count) = header.chunk_count {
        return chunk_count;
    }
    if tiled_flag && let Some((tile_w, tile_h, mode)) = header.tiles {
        let width = u64::from(header.width);
        let height = u64::from(header.height);
        let tw = u64::from(tile_w);
        let th = u64::from(tile_h);
        let tiles_at = |w: u64, h: u64| -> u64 { w.div_ceil(tw).saturating_mul(h.div_ceil(th)) };
        return match mode {
            0 => tiles_at(width, height),
            1 => {
                let max_dim = header.width.max(header.height);
                let levels = (32 - max_dim.leading_zeros()).max(1);
                let mut total = 0u64;
                for level in 0..levels {
                    let wl = u64::from((header.width >> level).max(1));
                    let hl = u64::from((header.height >> level).max(1));
                    total = total.saturating_add(tiles_at(wl, hl));
                }
                total
            }
            2 => {
                let lx = 32 - header.width.leading_zeros();
                let ly = 32 - header.height.leading_zeros();
                let mut total = 0u64;
                for x in 0..lx {
                    let wl = u64::from((header.width >> x).max(1));
                    for y in 0..ly {
                        let hl = u64::from((header.height >> y).max(1));
                        total = total.saturating_add(tiles_at(wl, hl));
                    }
                }
                total
            }
            _ => 0,
        };
    }
    let lines = lines_per_block(header.compression_code);
    u64::from(header.height).div_ceil(lines)
}

fn summarize_offset_table(
    data: &[u8],
    start: usize,
    expected_entries: u64,
    chunk_data_start: usize,
) -> Result<Value, String> {
    let read_entries = expected_entries.min(MAX_EXR_OFFSET_ENTRIES);
    let read_usize = usize::try_from(read_entries)
        .map_err(|_| "EXR offset table size exceeds address space".to_string())?;
    let byte_len = read_usize
        .checked_mul(8)
        .ok_or_else(|| "EXR offset table size overflow".to_string())?;
    let end = start
        .checked_add(byte_len)
        .ok_or_else(|| "EXR offset table offset overflow".to_string())?;
    if end > data.len() {
        return Err("truncated EXR offset table".to_string());
    }
    let mut min_offset: Option<u64> = None;
    let mut max_offset: Option<u64> = None;
    let mut monotonic = true;
    let mut previous: Option<u64> = None;
    let mut within_bounds = true;
    for index in 0..read_usize {
        let offset = start + index * 8;
        let raw = &data[offset..offset + 8];
        let value = u64::from_le_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ]);
        min_offset = Some(min_offset.map_or(value, |current| current.min(value)));
        max_offset = Some(max_offset.map_or(value, |current| current.max(value)));
        if let Some(previous) = previous
            && value < previous
        {
            monotonic = false;
        }
        previous = Some(value);
        let file_len = data.len() as u64;
        if value != 0 && (value < chunk_data_start as u64 || value >= file_len) {
            within_bounds = false;
        }
    }
    Ok(json!({
        "entries": expected_entries,
        "entries_read": read_entries,
        "truncated": expected_entries > read_entries,
        "min_offset": min_offset,
        "max_offset": max_offset,
        "monotonic": monotonic,
        "within_bounds": within_bounds,
    }))
}

/// Parse an OpenEXR file into a deterministic semantic header model.
pub fn parse_exr(bytes: &[u8]) -> Result<Value, String> {
    let mut cursor = ExrCursor::new(bytes);
    if cursor.remaining() < 8 {
        return Err("truncated EXR magic/version".to_string());
    }
    let magic = cursor.u32()?;
    if magic != EXR_MAGIC {
        return Err("invalid EXR magic number".to_string());
    }
    let version_field = cursor.u32()?;
    if version_field & 0xff != EXR_VERSION {
        return Err(format!("unsupported EXR version {}", version_field & 0xff));
    }
    if version_field & !(ALLOWED_FLAGS | 0xff) != 0 {
        return Err("unsupported EXR version flags".to_string());
    }
    let tiled = version_field & FLAG_TILED != 0;
    let long_names = version_field & FLAG_LONG_NAMES != 0;
    let deep = version_field & FLAG_NON_IMAGE != 0;
    let multipart = version_field & FLAG_MULTIPART != 0;

    let mut headers = Vec::new();
    loop {
        if headers.len() >= MAX_EXR_PARTS {
            return Err("EXR part count exceeds parsing limit".to_string());
        }
        let header = parse_exr_header(&mut cursor)?;
        headers.push(header);
        if !multipart {
            break;
        }
        match cursor.peek() {
            Some(0) => {
                cursor.u8()?;
                break;
            }
            Some(_) => {}
            None => return Err("truncated EXR multipart header list".to_string()),
        }
    }
    if headers.is_empty() {
        return Err("EXR file has no headers".to_string());
    }

    let tables_start = cursor.pos;
    let expected_counts: Vec<u64> = headers
        .iter()
        .map(|header| compute_expected_chunks(header, tiled))
        .collect();
    let total_table_entries = expected_counts
        .iter()
        .try_fold(0u64, |acc, count| acc.checked_add(*count))
        .ok_or_else(|| "EXR offset table count overflow".to_string())?;
    let total_table_bytes = total_table_entries
        .checked_mul(8)
        .ok_or_else(|| "EXR offset table size overflow".to_string())?;
    let table_bytes_usize = usize::try_from(total_table_bytes)
        .map_err(|_| "EXR offset table exceeds address space".to_string())?;
    let chunk_data_start = tables_start
        .checked_add(table_bytes_usize)
        .ok_or_else(|| "EXR offset table offset overflow".to_string())?;
    if chunk_data_start > bytes.len() {
        return Err("truncated EXR offset tables".to_string());
    }

    let mut offset_tables = Vec::with_capacity(headers.len());
    let mut table_offset = tables_start;
    for expected in &expected_counts {
        let summary = summarize_offset_table(bytes, table_offset, *expected, chunk_data_start)?;
        offset_tables.push(summary);
        let table_byte_len = expected
            .checked_mul(8)
            .ok_or_else(|| "EXR offset table size overflow".to_string())?;
        let table_byte_len = usize::try_from(table_byte_len)
            .map_err(|_| "EXR offset table exceeds address space".to_string())?;
        table_offset = table_offset
            .checked_add(table_byte_len)
            .ok_or_else(|| "EXR offset table offset overflow".to_string())?;
    }

    Ok(json!({
        "format": "exr",
        "version": EXR_VERSION,
        "flags": {
            "tiled": tiled,
            "long_names": long_names,
            "deep": deep,
            "multipart": multipart,
        },
        "part_count": headers.len(),
        "headers": headers.into_iter().map(|header| Value::Object(header.map)).collect::<Vec<_>>(),
        "offset_tables": offset_tables,
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/exr.rs"]
mod tests;
