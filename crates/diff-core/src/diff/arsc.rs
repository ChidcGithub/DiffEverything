use serde_json::{Map, Value};
use std::collections::BTreeMap;

const RES_STRING_POOL_TYPE: u16 = 0x0001;
const RES_TABLE_TYPE: u16 = 0x0002;
const RES_TABLE_PACKAGE_TYPE: u16 = 0x0200;
const RES_TABLE_TYPE_TYPE: u16 = 0x0201;
const RES_TABLE_ENTRY_FLAG_COMPLEX: u16 = 0x0001;
const RES_TABLE_TYPE_FLAG_SPARSE: u8 = 0x01;
const RES_TABLE_TYPE_FLAG_OFFSET16: u8 = 0x02;

/// Parse `resources.arsc` into a stable JSON object keyed by
/// `package/type/key/config`. Values carry the resource id as well so a type-id
/// shift is visible even when the symbolic name stays the same.
pub fn parse(bytes: &[u8]) -> Result<Value, String> {
    let table = chunk(bytes, 0)?;
    if table.kind != RES_TABLE_TYPE {
        return Err("arsc: not a resource table".to_string());
    }
    let mut position = table.start + table.header_size;
    let mut value_strings: Vec<String> = Vec::new();
    let mut resources: BTreeMap<String, Value> = BTreeMap::new();
    while position + 8 <= table.end {
        let child = chunk(bytes, position)?;
        if child.end > table.end {
            return Err("arsc: child chunk exceeds table".to_string());
        }
        match child.kind {
            RES_STRING_POOL_TYPE if value_strings.is_empty() => {
                value_strings = string_pool(bytes, child)?;
            }
            RES_TABLE_PACKAGE_TYPE => {
                parse_package(bytes, child, &value_strings, &mut resources)?;
            }
            _ => {}
        }
        position = child.end;
    }
    if resources.is_empty() {
        return Err("arsc: no resource packages".to_string());
    }
    Ok(Value::Object(resources.into_iter().collect()))
}

#[derive(Debug, Clone, Copy)]
struct Chunk {
    start: usize,
    kind: u16,
    header_size: usize,
    end: usize,
}

fn chunk(bytes: &[u8], position: usize) -> Result<Chunk, String> {
    let header = bytes
        .get(position..position + 8)
        .ok_or_else(|| "arsc: truncated chunk header".to_string())?;
    let kind = u16::from_le_bytes([header[0], header[1]]);
    let header_size = u16::from_le_bytes([header[2], header[3]]) as usize;
    let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if header_size < 8 || size < header_size || position.saturating_add(size) > bytes.len() {
        return Err("arsc: invalid chunk bounds".to_string());
    }
    Ok(Chunk {
        start: position,
        kind,
        header_size,
        end: position + size,
    })
}

fn string_pool(bytes: &[u8], pool: Chunk) -> Result<Vec<String>, String> {
    let base = pool.start;
    let count = u32_at(bytes, base, 8)? as usize;
    let flags = u32_at(bytes, base, 16)?;
    let strings_start = u32_at(bytes, base, 20)? as usize;
    let offsets_position = base + pool.header_size;
    let offsets_end = offsets_position
        .checked_add(4 * count)
        .ok_or_else(|| "arsc: string pool offsets overflow".to_string())?;
    if offsets_end > pool.end {
        return Err("arsc: string pool offsets truncated".to_string());
    }
    let mut strings = Vec::with_capacity(count);
    for index in 0..count {
        let offset = u32_at(bytes, offsets_position, index * 4)? as usize;
        let position = base
            .checked_add(strings_start)
            .and_then(|value| value.checked_add(offset))
            .ok_or_else(|| "arsc: string offset overflow".to_string())?;
        strings.push(string_at(bytes, position, flags)?);
    }
    Ok(strings)
}

fn string_at(bytes: &[u8], mut position: usize, flags: u32) -> Result<String, String> {
    if flags & 0x100 != 0 {
        let (length, used) = utf8_length(bytes, position)?;
        position += used;
        let end = position
            .checked_add(length)
            .ok_or_else(|| "arsc: UTF-8 string overflow".to_string())?;
        let data = bytes
            .get(position..end)
            .ok_or_else(|| "arsc: truncated UTF-8 string".to_string())?;
        Ok(String::from_utf8_lossy(data).into_owned())
    } else {
        let (length, used) = utf16_length(bytes, position)?;
        position += used;
        let end = position
            .checked_add(length.saturating_mul(2))
            .ok_or_else(|| "arsc: UTF-16 string overflow".to_string())?;
        let data = bytes
            .get(position..end)
            .ok_or_else(|| "arsc: truncated UTF-16 string".to_string())?;
        let units = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect::<Vec<_>>();
        Ok(String::from_utf16_lossy(&units))
    }
}

fn utf8_length(bytes: &[u8], position: usize) -> Result<(usize, usize), String> {
    let first = *bytes
        .get(position)
        .ok_or_else(|| "arsc: truncated string length".to_string())?;
    if first & 0x80 == 0 {
        return Ok((usize::from(first), 1));
    }
    let second = *bytes
        .get(position + 1)
        .ok_or_else(|| "arsc: truncated UTF-8 length".to_string())?;
    Ok((((usize::from(first & 0x7f)) << 8) | usize::from(second), 2))
}

fn utf16_length(bytes: &[u8], position: usize) -> Result<(usize, usize), String> {
    let first = u16_at(bytes, position, 0)?;
    if first & 0x8000 == 0 {
        return Ok((usize::from(first), 2));
    }
    let second = u16_at(bytes, position, 2)?;
    Ok((
        ((usize::from(first & 0x7fff)) << 16) | usize::from(second),
        4,
    ))
}

fn parse_package(
    bytes: &[u8],
    package: Chunk,
    value_strings: &[String],
    resources: &mut BTreeMap<String, Value>,
) -> Result<(), String> {
    if package.header_size < 284 {
        return Err("arsc: package header is too small".to_string());
    }
    let package_id = u32_at(bytes, package.start, 8)?;
    let package_name = utf16_name(bytes, package.start + 12, 128)?;
    let type_strings_offset = u32_at(bytes, package.start, 268)? as usize;
    let key_strings_offset = u32_at(bytes, package.start, 276)? as usize;
    let type_id_offset = if package.header_size >= 288 {
        u32_at(bytes, package.start, 284)?
    } else {
        0
    };
    let type_names = if type_strings_offset == 0 {
        Vec::new()
    } else {
        let pool = chunk(bytes, package.start + type_strings_offset)?;
        string_pool(bytes, pool)?
    };
    let key_names = if key_strings_offset == 0 {
        Vec::new()
    } else {
        let pool = chunk(bytes, package.start + key_strings_offset)?;
        string_pool(bytes, pool)?
    };

    let mut position = package.start + package.header_size;
    while position + 8 <= package.end {
        let child = chunk(bytes, position)?;
        if child.end > package.end {
            return Err("arsc: package child exceeds package".to_string());
        }
        if child.kind == RES_TABLE_TYPE_TYPE {
            parse_type(
                bytes,
                child,
                package_id,
                type_id_offset,
                &package_name,
                &type_names,
                &key_names,
                value_strings,
                resources,
            )?;
        }
        position = child.end;
    }
    Ok(())
}

fn utf16_name(bytes: &[u8], position: usize, units: usize) -> Result<String, String> {
    let data = bytes
        .get(position..position + units * 2)
        .ok_or_else(|| "arsc: truncated package name".to_string())?;
    let mut output = Vec::new();
    for pair in data.as_chunks::<2>().0 {
        let value = u16::from_le_bytes(*pair);
        if value == 0 {
            break;
        }
        output.push(value);
    }
    Ok(String::from_utf16_lossy(&output))
}

#[allow(clippy::too_many_arguments)]
fn parse_type(
    bytes: &[u8],
    type_chunk: Chunk,
    package_id: u32,
    type_id_offset: u32,
    package_name: &str,
    type_names: &[String],
    key_names: &[String],
    value_strings: &[String],
    resources: &mut BTreeMap<String, Value>,
) -> Result<(), String> {
    if type_chunk.header_size < 24 {
        return Err("arsc: type header is too small".to_string());
    }
    let type_id = *bytes
        .get(type_chunk.start + 8)
        .ok_or_else(|| "arsc: truncated type id".to_string())?;
    let flags = *bytes
        .get(type_chunk.start + 9)
        .ok_or_else(|| "arsc: truncated type flags".to_string())?;
    let entry_count = u32_at(bytes, type_chunk.start, 12)? as usize;
    let entries_start = type_chunk.start + u32_at(bytes, type_chunk.start, 16)? as usize;
    if entries_start > type_chunk.end {
        return Err("arsc: entries start exceeds type chunk".to_string());
    }
    let config_end = type_chunk.start + type_chunk.header_size;
    let config = config_key(
        bytes
            .get(type_chunk.start + 20..config_end)
            .ok_or_else(|| "arsc: truncated config".to_string())?,
    );
    let type_name = type_names
        .get(usize::from(type_id).saturating_sub(1))
        .cloned()
        .unwrap_or_else(|| format!("type_{type_id}"));
    let offsets_position = type_chunk.start + type_chunk.header_size;

    let mut entries: Vec<(usize, usize)> = Vec::new();
    if flags & RES_TABLE_TYPE_FLAG_SPARSE != 0 {
        for index in 0..entry_count {
            let position = offsets_position + index * 4;
            let entry_index = u16_at(bytes, position, 0)? as usize;
            let offset = u16_at(bytes, position, 2)? as usize * 4;
            entries.push((entry_index, offset));
        }
    } else if flags & RES_TABLE_TYPE_FLAG_OFFSET16 != 0 {
        for index in 0..entry_count {
            let offset = u16_at(bytes, offsets_position + index * 2, 0)? as usize;
            if offset != 0xffff {
                entries.push((index, offset * 4));
            }
        }
    } else {
        for index in 0..entry_count {
            let offset = u32_at(bytes, offsets_position, index * 4)? as usize;
            if offset != 0xffff_ffff {
                entries.push((index, offset));
            }
        }
    }

    for (entry_index, offset) in entries {
        let entry_position = entries_start
            .checked_add(offset)
            .ok_or_else(|| "arsc: entry offset overflow".to_string())?;
        let entry_size = u16_at(bytes, entry_position, 0)? as usize;
        let entry_flags = u16_at(bytes, entry_position, 2)?;
        let key_index = u32_at(bytes, entry_position, 4)? as usize;
        let key_name = key_names
            .get(key_index)
            .cloned()
            .unwrap_or_else(|| format!("key_{key_index}"));
        let value = if entry_flags & RES_TABLE_ENTRY_FLAG_COMPLEX != 0 {
            complex_value(bytes, entry_position, value_strings)?
        } else {
            let value_position = entry_position
                .checked_add(entry_size)
                .ok_or_else(|| "arsc: value offset overflow".to_string())?;
            simple_value(bytes, value_position, value_strings)?
        };
        let effective_type = u32::from(type_id).saturating_add(type_id_offset);
        let resource_id = (package_id << 24) | (effective_type << 16) | entry_index as u32;
        let path = format!("{package_name}/{type_name}/{key_name}/{config}");
        resources.insert(path, Value::String(format!("0x{resource_id:08x} {value}")));
    }
    Ok(())
}

fn complex_value(
    bytes: &[u8],
    entry_position: usize,
    strings: &[String],
) -> Result<String, String> {
    let parent = u32_at(bytes, entry_position, 8)?;
    let count = u32_at(bytes, entry_position, 12)? as usize;
    let mut map = Map::new();
    for index in 0..count {
        let position = entry_position + 16 + index * 12;
        let name = u32_at(bytes, position, 0)?;
        let value = simple_value(bytes, position + 4, strings)?;
        map.insert(format!("0x{name:08x}"), Value::String(value));
    }
    Ok(format!(
        "bag(parent=0x{parent:08x}, {})",
        serde_json::to_string(&Value::Object(map)).unwrap_or_default()
    ))
}

fn simple_value(bytes: &[u8], position: usize, strings: &[String]) -> Result<String, String> {
    let size = u16_at(bytes, position, 0)?;
    let data_type = *bytes
        .get(position + 3)
        .ok_or_else(|| "arsc: truncated value type".to_string())?;
    let data = u32_at(bytes, position, 4)?;
    Ok(match data_type {
        0x00 => "null".to_string(),
        0x01 => format!("@0x{data:08x}"),
        0x02 => format!("?0x{data:08x}"),
        0x03 => strings
            .get(data as usize)
            .cloned()
            .unwrap_or_else(|| format!("string#{data}")),
        0x04 => format!("{:?}", f32::from_bits(data)),
        0x05 => format!("dimension(0x{data:08x})"),
        0x06 => format!("fraction(0x{data:08x})"),
        0x07 => format!("@dynamic/0x{data:08x}"),
        0x08 => format!("?dynamic/0x{data:08x}"),
        0x10 => (data as i32).to_string(),
        0x11 => format!("0x{data:x}"),
        0x12 => (data != 0).to_string(),
        0x1c..=0x1f => format!("#{data:08x}"),
        other => format!("type=0x{other:02x},data=0x{data:08x},size={size}"),
    })
}

fn config_key(config: &[u8]) -> String {
    if config.len() < 4 {
        return "config?".to_string();
    }
    let size = u32::from_le_bytes([config[0], config[1], config[2], config[3]]) as usize;
    let config = config.get(..size.min(config.len())).unwrap_or(config);
    let mut parts = Vec::new();
    if config.len() >= 8 {
        let mcc = u16::from_le_bytes([config[4], config[5]]);
        let mnc = u16::from_le_bytes([config[6], config[7]]);
        if mcc != 0 {
            parts.push(format!("mcc={mcc}"));
        }
        if mnc != 0 {
            parts.push(format!("mnc={mnc}"));
        }
    }
    if config.len() >= 12 {
        let language = config_bytes(&config[8..10]);
        let country = config_bytes(&config[10..12]);
        if !language.is_empty() {
            parts.push(format!("lang={language}"));
        }
        if !country.is_empty() {
            parts.push(format!("country={country}"));
        }
    }
    if config.len() >= 14 {
        if config[12] != 0 {
            parts.push(format!("orientation={}", config[12]));
        }
        if config[13] != 0 {
            parts.push(format!("touchscreen={}", config[13]));
        }
    }
    if config.len() >= 16 {
        let density = u16::from_le_bytes([config[14], config[15]]);
        if density != 0 {
            parts.push(format!("density={density}"));
        }
    }
    if config.len() >= 20 {
        if config[16] != 0 {
            parts.push(format!("keyboard={}", config[16]));
        }
        if config[17] != 0 {
            parts.push(format!("navigation={}", config[17]));
        }
    }
    if config.len() >= 24 {
        let width = u16::from_le_bytes([config[20], config[21]]);
        let height = u16::from_le_bytes([config[22], config[23]]);
        if width != 0 || height != 0 {
            parts.push(format!("screen={width}x{height}"));
        }
    }
    if config.len() >= 28 {
        let sdk = u16::from_le_bytes([config[24], config[25]]);
        if sdk != 0 {
            parts.push(format!("sdk={sdk}"));
        }
    }
    if config.len() >= 30 {
        if config[28] != 0 {
            parts.push(format!("screen_layout={}", config[28]));
        }
        if config[29] != 0 {
            parts.push(format!("ui_mode={}", config[29]));
        }
    }
    if config.len() >= 32 {
        let smallest = u16::from_le_bytes([config[30], config[31]]);
        if smallest != 0 {
            parts.push(format!("smallest_width_dp={smallest}"));
        }
    }
    if config.len() >= 36 {
        let width = u16::from_le_bytes([config[32], config[33]]);
        let height = u16::from_le_bytes([config[34], config[35]]);
        if width != 0 || height != 0 {
            parts.push(format!("dp={width}x{height}"));
        }
    }
    if config.len() >= 40 {
        let script = config_bytes(&config[36..40]);
        if !script.is_empty() {
            parts.push(format!("script={script}"));
        }
    }
    if config.len() >= 48 {
        let variant = config_bytes(&config[40..48]);
        if !variant.is_empty() {
            parts.push(format!("variant={variant}"));
        }
    }
    if config.len() >= 50 {
        if config[48] != 0 {
            parts.push(format!("screen_layout2={}", config[48]));
        }
        if config[49] != 0 {
            parts.push(format!("color_mode={}", config[49]));
        }
    }
    if config.len() > 52 && config[52..].iter().any(|byte| *byte != 0) {
        parts.push(format!("raw={}", hex(&config[52..])));
    }
    if parts.is_empty() {
        "default".to_string()
    } else {
        parts.join(",")
    }
}

fn config_bytes(bytes: &[u8]) -> String {
    let text: String = bytes
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| char::from(*byte))
        .collect();
    text.trim().to_string()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn u32_at(bytes: &[u8], base: usize, offset: usize) -> Result<u32, String> {
    let position = base
        .checked_add(offset)
        .ok_or_else(|| "arsc: offset overflow".to_string())?;
    let data = bytes
        .get(position..position + 4)
        .ok_or_else(|| "arsc: truncated u32".to_string())?;
    Ok(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
}

fn u16_at(bytes: &[u8], base: usize, offset: usize) -> Result<u16, String> {
    let position = base
        .checked_add(offset)
        .ok_or_else(|| "arsc: offset overflow".to_string())?;
    let data = bytes
        .get(position..position + 2)
        .ok_or_else(|| "arsc: truncated u16".to_string())?;
    Ok(u16::from_le_bytes([data[0], data[1]]))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/arsc.rs"]
mod tests;
