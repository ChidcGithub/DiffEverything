use serde_json::{Map, Value, json};

const ICO_HEADER_BYTES: usize = 6;
const ICO_ENTRY_BYTES: usize = 16;
const ICO_TYPE_ICON: u16 = 1;
const ICO_TYPE_CURSOR: u16 = 2;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Signature (8) + IHDR length/type/data/CRC (25).
const PNG_IHDR_END: usize = 33;
const DIB_HEADER_SIZES: [usize; 7] = [12, 40, 52, 56, 64, 108, 124];

/// Parse an ICO/CUR container into a semantic image model.
///
/// Each directory entry is described by its declared size, bit depth, embedded
/// format (PNG or BMP/DIB) and payload digest. Cursor entries expose hotspot
/// coordinates instead of icon planes/bit-count fields. Directory entries are
/// validated for bounds and overlapping payloads and sorted into a canonical
/// order so directory reordering does not create semantic differences.
/// Pixel-level comparison for PNG entries is still handled by the image
/// comparator when ICO is used as an archive; this model focuses on the
/// container metadata.
pub fn parse_ico(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < ICO_HEADER_BYTES {
        return Err("truncated ICO header".to_string());
    }
    let reserved = u16_at(bytes, 0)?;
    let image_type = u16_at(bytes, 2)?;
    let count = usize::from(u16_at(bytes, 4)?);
    if reserved != 0 {
        return Err("invalid ICO header: reserved field is non-zero".to_string());
    }
    let is_cursor = match image_type {
        ICO_TYPE_ICON => false,
        ICO_TYPE_CURSOR => true,
        _ => return Err(format!("invalid ICO header type {image_type}")),
    };
    if count == 0 {
        return Err("ICO directory contains no images".to_string());
    }
    let directory_size = count
        .checked_mul(ICO_ENTRY_BYTES)
        .ok_or_else(|| "ICO directory size overflow".to_string())?;
    let directory_end = ICO_HEADER_BYTES
        .checked_add(directory_size)
        .ok_or_else(|| "ICO directory size overflow".to_string())?;
    if directory_end > bytes.len() {
        return Err("truncated ICO directory".to_string());
    }

    let mut entries = Vec::with_capacity(count);
    let mut ranges = Vec::with_capacity(count);
    for index in 0..count {
        let start = ICO_HEADER_BYTES + index * ICO_ENTRY_BYTES;
        let entry = &bytes[start..start + ICO_ENTRY_BYTES];
        if entry[3] != 0 {
            return Err(format!("ICO entry {index} has a non-zero reserved byte"));
        }
        let width = dimension(entry[0]);
        let height = dimension(entry[1]);
        let color_count = entry[2];
        let field_a = u16::from_le_bytes([entry[4], entry[5]]);
        let field_b = u16::from_le_bytes([entry[6], entry[7]]);
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        if size == 0 {
            return Err(format!("ICO entry {index} has an empty image payload"));
        }
        if offset < directory_end {
            return Err(format!("ICO entry {index} payload overlaps the directory"));
        }
        let end = offset
            .checked_add(size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| format!("ICO entry {index} image data is out of range"))?;
        entries.push(DirectoryEntry {
            index,
            width,
            height,
            color_count,
            field_a,
            field_b,
            size,
            offset,
            end,
        });
        ranges.push((offset, end));
    }

    ranges.sort_unstable();
    if ranges.windows(2).any(|pair| pair[1].0 < pair[0].1) {
        return Err("ICO image payload ranges overlap".to_string());
    }

    let mut images = Vec::with_capacity(count);
    for entry in entries {
        let data = &bytes[entry.offset..entry.end];
        let payload = classify_payload(data)
            .map_err(|error| format!("ICO entry {}: {error}", entry.index))?;
        let format = payload.format();
        let digest = format!("{:016x}", fnv1a64(data));

        let mut image = Map::new();
        image.insert("width".to_string(), Value::from(entry.width));
        image.insert("height".to_string(), Value::from(entry.height));
        image.insert("color_count".to_string(), Value::from(entry.color_count));
        if is_cursor {
            image.insert("hotspot_x".to_string(), Value::from(entry.field_a));
            image.insert("hotspot_y".to_string(), Value::from(entry.field_b));
        } else {
            image.insert("planes".to_string(), Value::from(entry.field_a));
            image.insert("bit_count".to_string(), Value::from(entry.field_b));
        }
        image.insert("format".to_string(), Value::String(format.to_string()));
        match payload {
            Payload::Png(info) => {
                image.insert("png_width".to_string(), Value::from(info.width));
                image.insert("png_height".to_string(), Value::from(info.height));
                image.insert("png_bit_depth".to_string(), Value::from(info.bit_depth));
                image.insert("png_color_type".to_string(), Value::from(info.color_type));
            }
            Payload::Dib(info) => {
                image.insert("dib_width".to_string(), Value::from(info.width));
                image.insert(
                    "dib_height".to_string(),
                    Value::from(if info.height > 0 {
                        info.height / 2
                    } else {
                        info.height
                    }),
                );
                image.insert("dib_bit_count".to_string(), Value::from(info.bit_count));
            }
            Payload::Raw => {}
        }
        image.insert("size".to_string(), Value::from(entry.size));
        image.insert("digest".to_string(), Value::String(digest.clone()));

        images.push(ParsedImage {
            width: entry.width,
            height: entry.height,
            color_count: entry.color_count,
            field_a: entry.field_a,
            field_b: entry.field_b,
            format,
            size: entry.size,
            digest,
            value: Value::Object(image),
        });
    }

    images.sort_by(|left, right| {
        left.width
            .cmp(&right.width)
            .then(left.height.cmp(&right.height))
            .then(left.field_b.cmp(&right.field_b))
            .then(left.field_a.cmp(&right.field_a))
            .then(left.color_count.cmp(&right.color_count))
            .then(left.format.cmp(right.format))
            .then(left.size.cmp(&right.size))
            .then_with(|| left.digest.cmp(&right.digest))
    });

    Ok(json!({
        "format": "ico",
        "type": if is_cursor { "cursor" } else { "icon" },
        "image_count": count,
        "images": images
            .into_iter()
            .map(|image| image.value)
            .collect::<Vec<_>>(),
    }))
}

struct DirectoryEntry {
    index: usize,
    width: u32,
    height: u32,
    color_count: u8,
    field_a: u16,
    field_b: u16,
    size: usize,
    offset: usize,
    end: usize,
}

struct ParsedImage {
    width: u32,
    height: u32,
    color_count: u8,
    field_a: u16,
    field_b: u16,
    format: &'static str,
    size: usize,
    digest: String,
    value: Value,
}

struct PngInfo {
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
}

struct DibInfo {
    width: i32,
    height: i32,
    bit_count: u16,
}

enum Payload {
    Png(PngInfo),
    Dib(DibInfo),
    Raw,
}

impl Payload {
    fn format(&self) -> &'static str {
        match self {
            Self::Png(_) => "png",
            Self::Dib(_) => "bmp",
            Self::Raw => "raw",
        }
    }
}

fn dimension(raw: u8) -> u32 {
    if raw == 0 { 256 } else { u32::from(raw) }
}

fn classify_payload(data: &[u8]) -> Result<Payload, String> {
    if data.starts_with(PNG_SIGNATURE) {
        return parse_png(data).map(Payload::Png);
    }
    if let Some(info) = parse_dib(data)? {
        return Ok(Payload::Dib(info));
    }
    Ok(Payload::Raw)
}

fn parse_png(data: &[u8]) -> Result<PngInfo, String> {
    if data.len() < PNG_IHDR_END {
        return Err("truncated PNG header".to_string());
    }
    let length = u32_be_at(data, 8)?;
    if length != 13 {
        return Err(format!("invalid PNG IHDR length {length}"));
    }
    if data.get(12..16) != Some(b"IHDR".as_slice()) {
        return Err("PNG payload does not start with IHDR".to_string());
    }
    let width = u32_be_at(data, 16)?;
    let height = u32_be_at(data, 20)?;
    if width == 0 || height == 0 {
        return Err("invalid PNG dimensions".to_string());
    }
    let bit_depth = data[24];
    let color_type = data[25];
    let valid_depth = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    };
    if !valid_depth {
        return Err(format!(
            "invalid PNG color type {color_type} with bit depth {bit_depth}"
        ));
    }
    if data[26] != 0 || data[27] != 0 || data[28] > 1 {
        return Err("unsupported PNG IHDR compression, filter, or interlace method".to_string());
    }
    if u32_be_at(data, 29)? != crc32(&data[12..29]) {
        return Err("invalid PNG IHDR checksum".to_string());
    }
    Ok(PngInfo {
        width,
        height,
        bit_depth,
        color_type,
    })
}

fn parse_dib(data: &[u8]) -> Result<Option<DibInfo>, String> {
    if data.len() < 4 {
        return Ok(None);
    }
    let header_size = u32_at(data, 0)? as usize;
    if !DIB_HEADER_SIZES.contains(&header_size) {
        return Ok(None);
    }
    if data.len() < header_size {
        return Err(format!(
            "truncated DIB header: declared {header_size} bytes, found {}",
            data.len()
        ));
    }
    let (width, height, bit_count) = if header_size == 12 {
        (
            i32::from(u16::from_le_bytes([data[4], data[5]])),
            i32::from(u16::from_le_bytes([data[6], data[7]])),
            u16::from_le_bytes([data[10], data[11]]),
        )
    } else {
        (
            i32::from_le_bytes([data[4], data[5], data[6], data[7]]),
            i32::from_le_bytes([data[8], data[9], data[10], data[11]]),
            u16::from_le_bytes([data[14], data[15]]),
        )
    };
    if width <= 0 || height == 0 {
        return Err("invalid DIB dimensions".to_string());
    }
    Ok(Some(DibInfo {
        width,
        height,
        bit_count,
    }))
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| "truncated ICO".to_string())?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| "truncated ICO".to_string())?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| "truncated ICO".to_string())?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| "truncated ICO".to_string())?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn u32_be_at(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| "truncated ICO".to_string())?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| "truncated ICO".to_string())?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/ico.rs"]
mod tests;
