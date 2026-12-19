use serde_json::{Map, Value};
use std::collections::BTreeMap;

const RES_STRING_POOL_TYPE: u16 = 0x0001;
const RES_TABLE_TYPE: u16 = 0x0002;
const RES_TABLE_PACKAGE_TYPE: u16 = 0x0200;
const RES_TABLE_TYPE_TYPE: u16 = 0x0201;
const RES_TABLE_ENTRY_FLAG_COMPLEX: u16 = 0x0001;
const RES_TABLE_ENTRY_FLAG_COMPACT: u16 = 0x0008;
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
    if table.header_size < 12 {
        return Err("arsc: table header is too small".to_string());
    }
    let mut position = table
        .start
        .checked_add(table.header_size)
        .ok_or_else(|| "arsc: table header overflow".to_string())?;
    let mut value_strings: Vec<String> = Vec::new();
    let mut resources: BTreeMap<String, Value> = BTreeMap::new();
    while position.checked_add(8).is_some_and(|end| end <= table.end) {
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
    let header_end = position
        .checked_add(8)
        .ok_or_else(|| "arsc: chunk header overflow".to_string())?;
    let header = bytes
        .get(position..header_end)
        .ok_or_else(|| "arsc: truncated chunk header".to_string())?;
    let kind = u16::from_le_bytes([header[0], header[1]]);
    let header_size = u16::from_le_bytes([header[2], header[3]]) as usize;
    let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let end = position
        .checked_add(size)
        .ok_or_else(|| "arsc: chunk size overflow".to_string())?;
    if header_size < 8 || size < header_size || end > bytes.len() {
        return Err("arsc: invalid chunk bounds".to_string());
    }
    Ok(Chunk {
        start: position,
        kind,
        header_size,
        end,
    })
}

fn range_within(
    position: usize,
    length: usize,
    limit: usize,
    what: &str,
) -> Result<std::ops::Range<usize>, String> {
    let end = position
        .checked_add(length)
        .ok_or_else(|| format!("arsc: {what} overflow"))?;
    if end > limit {
        return Err(format!("arsc: {what} exceeds its chunk"));
    }
    Ok(position..end)
}

fn u16_in(bytes: &[u8], position: usize, limit: usize, what: &str) -> Result<u16, String> {
    let range = range_within(position, 2, limit, what)?;
    let data = &bytes[range];
    Ok(u16::from_le_bytes([data[0], data[1]]))
}

fn u32_in(bytes: &[u8], position: usize, limit: usize, what: &str) -> Result<u32, String> {
    let range = range_within(position, 4, limit, what)?;
    let data = &bytes[range];
    Ok(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
}

fn string_pool(bytes: &[u8], pool: Chunk) -> Result<Vec<String>, String> {
    if pool.kind != RES_STRING_POOL_TYPE {
        return Err("arsc: chunk is not a string pool".to_string());
    }
    if pool.header_size < 28 {
        return Err("arsc: string pool header is too small".to_string());
    }
    let base = pool.start;
    let count = u32_in(bytes, base + 8, pool.end, "string pool count")? as usize;
    let style_count = u32_in(bytes, base + 12, pool.end, "string pool style count")? as usize;
    let flags = u32_in(bytes, base + 16, pool.end, "string pool flags")?;
    let strings_start = u32_in(bytes, base + 20, pool.end, "string pool data offset")? as usize;
    let offsets_position = base
        .checked_add(pool.header_size)
        .ok_or_else(|| "arsc: string pool offsets overflow".to_string())?;
    let offsets_length = count
        .checked_mul(4)
        .ok_or_else(|| "arsc: string pool offsets overflow".to_string())?;
    let style_offsets_length = style_count
        .checked_mul(4)
        .ok_or_else(|| "arsc: string pool style offsets overflow".to_string())?;
    let entries_length = offsets_length
        .checked_add(style_offsets_length)
        .ok_or_else(|| "arsc: string pool offsets overflow".to_string())?;
    let offsets_end = offsets_position
        .checked_add(offsets_length)
        .ok_or_else(|| "arsc: string pool offsets overflow".to_string())?;
    let entries_end = offsets_position
        .checked_add(entries_length)
        .ok_or_else(|| "arsc: string pool offsets overflow".to_string())?;
    if entries_end > pool.end {
        return Err("arsc: string pool offsets truncated".to_string());
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let entries_length_with_header = pool
        .header_size
        .checked_add(entries_length)
        .ok_or_else(|| "arsc: string pool offsets overflow".to_string())?;
    let strings_position = base
        .checked_add(strings_start)
        .ok_or_else(|| "arsc: string data offset overflow".to_string())?;
    if strings_start < entries_length_with_header || strings_position > pool.end {
        return Err("arsc: string pool data offset is outside the pool".to_string());
    }
    let mut strings = Vec::with_capacity(count.min(4096));
    for index in 0..count {
        let offset = u32_in(
            bytes,
            offsets_position + index * 4,
            offsets_end,
            "string pool string offset",
        )? as usize;
        let position = strings_position
            .checked_add(offset)
            .ok_or_else(|| "arsc: string offset overflow".to_string())?;
        if position >= pool.end {
            return Err("arsc: string offset is outside the pool".to_string());
        }
        strings.push(string_at(bytes, position, flags, pool.end)?);
    }
    Ok(strings)
}

fn string_at(
    bytes: &[u8],
    mut position: usize,
    flags: u32,
    limit: usize,
) -> Result<String, String> {
    if flags & 0x100 != 0 {
        // UTF-8 pool strings carry a UTF-16 code-unit length followed by the
        // UTF-8 byte length. Both use the same 1-or-2 byte length encoding.
        let (_utf16_length, used) = utf8_length(bytes, position, limit)?;
        position = position
            .checked_add(used)
            .ok_or_else(|| "arsc: UTF-8 string overflow".to_string())?;
        let (length, used) = utf8_length(bytes, position, limit)?;
        position = position
            .checked_add(used)
            .ok_or_else(|| "arsc: UTF-8 string overflow".to_string())?;
        let end = position
            .checked_add(length)
            .ok_or_else(|| "arsc: UTF-8 string overflow".to_string())?;
        if end > limit {
            return Err("arsc: truncated UTF-8 string".to_string());
        }
        let data = bytes
            .get(position..end)
            .ok_or_else(|| "arsc: truncated UTF-8 string".to_string())?;
        Ok(String::from_utf8_lossy(data).into_owned())
    } else {
        let (length, used) = utf16_length(bytes, position, limit)?;
        position = position
            .checked_add(used)
            .ok_or_else(|| "arsc: UTF-16 string overflow".to_string())?;
        let byte_length = length
            .checked_mul(2)
            .ok_or_else(|| "arsc: UTF-16 string overflow".to_string())?;
        let end = position
            .checked_add(byte_length)
            .ok_or_else(|| "arsc: UTF-16 string overflow".to_string())?;
        if end > limit {
            return Err("arsc: truncated UTF-16 string".to_string());
        }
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

fn utf8_length(bytes: &[u8], position: usize, limit: usize) -> Result<(usize, usize), String> {
    let first_range = range_within(position, 1, limit, "UTF-8 string length")?;
    let first = bytes[first_range.start];
    if first & 0x80 == 0 {
        return Ok((usize::from(first), 1));
    }
    let second_position = position
        .checked_add(1)
        .ok_or_else(|| "arsc: UTF-8 length overflow".to_string())?;
    let second_range = range_within(second_position, 1, limit, "UTF-8 string length")?;
    let second = bytes[second_range.start];
    Ok((((usize::from(first & 0x7f)) << 8) | usize::from(second), 2))
}

fn utf16_length(bytes: &[u8], position: usize, limit: usize) -> Result<(usize, usize), String> {
    let first = u16_in(bytes, position, limit, "UTF-16 string length")?;
    if first & 0x8000 == 0 {
        return Ok((usize::from(first), 2));
    }
    let second_position = position
        .checked_add(2)
        .ok_or_else(|| "arsc: UTF-16 length overflow".to_string())?;
    let second = u16_in(bytes, second_position, limit, "UTF-16 string length")?;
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
    if package_id > 0xff {
        return Err("arsc: package id is out of range".to_string());
    }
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
        let position = package
            .start
            .checked_add(type_strings_offset)
            .ok_or_else(|| "arsc: type string pool offset overflow".to_string())?;
        if position >= package.end {
            return Err("arsc: type string pool offset is outside the package".to_string());
        }
        let pool = chunk(bytes, position)?;
        if pool.end > package.end {
            return Err("arsc: type string pool exceeds package".to_string());
        }
        if pool.kind != RES_STRING_POOL_TYPE {
            return Err("arsc: type strings chunk is not a string pool".to_string());
        }
        string_pool(bytes, pool)?
    };
    let key_names = if key_strings_offset == 0 {
        Vec::new()
    } else {
        let position = package
            .start
            .checked_add(key_strings_offset)
            .ok_or_else(|| "arsc: key string pool offset overflow".to_string())?;
        if position >= package.end {
            return Err("arsc: key string pool offset is outside the package".to_string());
        }
        let pool = chunk(bytes, position)?;
        if pool.end > package.end {
            return Err("arsc: key string pool exceeds package".to_string());
        }
        if pool.kind != RES_STRING_POOL_TYPE {
            return Err("arsc: key strings chunk is not a string pool".to_string());
        }
        string_pool(bytes, pool)?
    };

    let mut position = package
        .start
        .checked_add(package.header_size)
        .ok_or_else(|| "arsc: package header overflow".to_string())?;
    while position
        .checked_add(8)
        .is_some_and(|end| end <= package.end)
    {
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
    let length = units
        .checked_mul(2)
        .ok_or_else(|| "arsc: package name overflow".to_string())?;
    let end = position
        .checked_add(length)
        .ok_or_else(|| "arsc: package name overflow".to_string())?;
    let data = bytes
        .get(position..end)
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
    let type_start = type_chunk
        .start
        .checked_add(8)
        .ok_or_else(|| "arsc: type header overflow".to_string())?;
    let type_id = *bytes
        .get(type_start)
        .ok_or_else(|| "arsc: truncated type id".to_string())?;
    if type_id == 0 {
        return Err("arsc: type id is zero".to_string());
    }
    let flags = *bytes
        .get(type_start + 1)
        .ok_or_else(|| "arsc: truncated type flags".to_string())?;
    let entry_count = u32_in(
        bytes,
        type_chunk.start + 12,
        type_chunk.end,
        "type entry count",
    )? as usize;
    let entries_offset = u32_in(
        bytes,
        type_chunk.start + 16,
        type_chunk.end,
        "type entries offset",
    )? as usize;
    let entries_start = type_chunk
        .start
        .checked_add(entries_offset)
        .ok_or_else(|| "arsc: entries start overflow".to_string())?;
    if entries_start < type_chunk.start || entries_start > type_chunk.end {
        return Err("arsc: entries start exceeds type chunk".to_string());
    }
    let config_end = type_chunk
        .start
        .checked_add(type_chunk.header_size)
        .ok_or_else(|| "arsc: type config overflow".to_string())?;
    let config = config_key(
        bytes
            .get(type_chunk.start + 20..config_end)
            .ok_or_else(|| "arsc: truncated config".to_string())?,
    );
    let type_name = u32::from(type_id)
        .checked_sub(1)
        .and_then(|index| index.checked_sub(type_id_offset))
        .and_then(|index| type_names.get(index as usize))
        .cloned()
        .unwrap_or_else(|| format!("type_{type_id}"));
    let offsets_position = type_chunk
        .start
        .checked_add(type_chunk.header_size)
        .ok_or_else(|| "arsc: type offsets overflow".to_string())?;

    let (offset_width, use_sparse, use_offset16) = if flags & RES_TABLE_TYPE_FLAG_SPARSE != 0 {
        (4usize, true, false)
    } else if flags & RES_TABLE_TYPE_FLAG_OFFSET16 != 0 {
        (2usize, false, true)
    } else {
        (4usize, false, false)
    };
    let offsets_length = entry_count
        .checked_mul(offset_width)
        .ok_or_else(|| "arsc: type offsets overflow".to_string())?;
    let offsets_end = offsets_position
        .checked_add(offsets_length)
        .ok_or_else(|| "arsc: type offsets overflow".to_string())?;
    if offsets_end > type_chunk.end || entries_start < offsets_end {
        return Err("arsc: type offsets exceed type chunk".to_string());
    }

    let mut entries: Vec<(usize, usize)> = Vec::new();
    if use_sparse {
        for index in 0..entry_count {
            let position = offsets_position
                .checked_add(index * 4)
                .ok_or_else(|| "arsc: type offset overflow".to_string())?;
            let limit = position
                .checked_add(4)
                .ok_or_else(|| "arsc: type offset overflow".to_string())?;
            if limit > offsets_end {
                return Err("arsc: sparse type offset is truncated".to_string());
            }
            let entry_index = u16_in(bytes, position, limit, "sparse type index")? as usize;
            let offset = u16_in(bytes, position + 2, limit, "sparse entry offset")? as usize * 4;
            entries.push((entry_index, offset));
        }
    } else if use_offset16 {
        for index in 0..entry_count {
            let position = offsets_position
                .checked_add(index * 2)
                .ok_or_else(|| "arsc: type offset overflow".to_string())?;
            let limit = position
                .checked_add(2)
                .ok_or_else(|| "arsc: type offset overflow".to_string())?;
            if limit > offsets_end {
                return Err("arsc: type offset is truncated".to_string());
            }
            let offset = u16_in(bytes, position, limit, "type entry offset")? as usize;
            if offset != 0xffff {
                entries.push((index, offset * 4));
            }
        }
    } else {
        for index in 0..entry_count {
            let position = offsets_position
                .checked_add(index * 4)
                .ok_or_else(|| "arsc: type offset overflow".to_string())?;
            let limit = position
                .checked_add(4)
                .ok_or_else(|| "arsc: type offset overflow".to_string())?;
            if limit > offsets_end {
                return Err("arsc: type offset is truncated".to_string());
            }
            let offset = u32_in(bytes, position, limit, "type entry offset")? as usize;
            if offset != 0xffff_ffff {
                entries.push((index, offset));
            }
        }
    }

    for (entry_index, offset) in entries {
        let entry_position = entries_start
            .checked_add(offset)
            .ok_or_else(|| "arsc: entry offset overflow".to_string())?;
        let entry_header_end = entry_position
            .checked_add(8)
            .ok_or_else(|| "arsc: entry offset overflow".to_string())?;
        if entry_position < entries_start || entry_header_end > type_chunk.end {
            return Err("arsc: entry header exceeds type chunk".to_string());
        }
        let entry_size_or_key = u16_in(bytes, entry_position, type_chunk.end, "entry size")?;
        let entry_flags = u16_in(bytes, entry_position + 2, type_chunk.end, "entry flags")?;
        let (key_index, value) = if entry_flags & RES_TABLE_ENTRY_FLAG_COMPACT != 0 {
            let key_index = usize::from(entry_size_or_key);
            let data_type = (entry_flags >> 8) as u8;
            let data = u32_in(
                bytes,
                entry_position + 4,
                type_chunk.end,
                "compact entry value",
            )?;
            (key_index, format_value(data_type, data, value_strings, 8))
        } else {
            let entry_size = usize::from(entry_size_or_key);
            if entry_size < 8 {
                return Err("arsc: entry size is too small".to_string());
            }
            let key_index =
                u32_in(bytes, entry_position + 4, type_chunk.end, "entry key")? as usize;
            let value = if entry_flags & RES_TABLE_ENTRY_FLAG_COMPLEX != 0 {
                complex_value(
                    bytes,
                    entry_position,
                    entry_size,
                    type_chunk.end,
                    value_strings,
                )?
            } else {
                let value_position = entry_position
                    .checked_add(entry_size)
                    .ok_or_else(|| "arsc: value offset overflow".to_string())?;
                simple_value(bytes, value_position, type_chunk.end, value_strings)?
            };
            (key_index, value)
        };
        let key_name = key_names
            .get(key_index)
            .cloned()
            .unwrap_or_else(|| format!("key_{key_index}"));
        let resource_id = ((package_id & 0xff) << 24)
            | (u32::from(type_id) << 16)
            | (entry_index as u32 & 0xffff);
        let path = format!("{package_name}/{type_name}/{key_name}/{config}");
        resources.insert(path, Value::String(format!("0x{resource_id:08x} {value}")));
    }
    Ok(())
}

fn complex_value(
    bytes: &[u8],
    entry_position: usize,
    entry_size: usize,
    limit: usize,
    strings: &[String],
) -> Result<String, String> {
    if entry_size < 16 {
        return Err("arsc: complex entry size is too small".to_string());
    }
    let header_end = entry_position
        .checked_add(16)
        .ok_or_else(|| "arsc: complex entry overflow".to_string())?;
    if header_end > limit {
        return Err("arsc: complex entry header exceeds type chunk".to_string());
    }
    let map_start = entry_position
        .checked_add(entry_size)
        .ok_or_else(|| "arsc: complex entry overflow".to_string())?;
    if map_start > limit {
        return Err("arsc: complex entry exceeds type chunk".to_string());
    }
    let parent = u32_in(bytes, entry_position + 8, header_end, "complex parent")?;
    let count = u32_in(
        bytes,
        entry_position + 12,
        header_end,
        "complex entry count",
    )? as usize;
    let map_length = count
        .checked_mul(12)
        .ok_or_else(|| "arsc: complex entry map overflow".to_string())?;
    let map_end = map_start
        .checked_add(map_length)
        .ok_or_else(|| "arsc: complex entry map overflow".to_string())?;
    if map_end > limit {
        return Err("arsc: complex entry map exceeds type chunk".to_string());
    }
    let mut map = Map::new();
    for index in 0..count {
        let offset = index
            .checked_mul(12)
            .ok_or_else(|| "arsc: complex entry map overflow".to_string())?;
        let position = map_start
            .checked_add(offset)
            .ok_or_else(|| "arsc: complex entry map overflow".to_string())?;
        let entry_limit = position
            .checked_add(12)
            .ok_or_else(|| "arsc: complex entry map overflow".to_string())?;
        let name = u32_in(bytes, position, entry_limit, "complex entry name")?;
        let value = simple_value(bytes, position + 4, entry_limit, strings)?;
        map.insert(format!("0x{name:08x}"), Value::String(value));
    }
    Ok(format!(
        "bag(parent=0x{parent:08x}, {})",
        serde_json::to_string(&Value::Object(map)).unwrap_or_default()
    ))
}

fn simple_value(
    bytes: &[u8],
    position: usize,
    limit: usize,
    strings: &[String],
) -> Result<String, String> {
    let size = u16_in(bytes, position, limit, "simple value size")? as usize;
    if size < 8 {
        return Err("arsc: simple value size is too small".to_string());
    }
    let value_end = position
        .checked_add(size)
        .ok_or_else(|| "arsc: simple value overflow".to_string())?;
    if value_end > limit {
        return Err("arsc: simple value exceeds type chunk".to_string());
    }
    let data_type = *bytes
        .get(position + 3)
        .ok_or_else(|| "arsc: truncated value type".to_string())?;
    let data = u32_in(bytes, position + 4, value_end, "simple value data")?;
    Ok(format_value(data_type, data, strings, size))
}

fn format_value(data_type: u8, data: u32, strings: &[String], size: usize) -> String {
    match data_type {
        0x00 => match data {
            0 => "null".to_string(),
            1 => "null(empty)".to_string(),
            _ => format!("null(0x{data:08x})"),
        },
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
    }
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
        let language = unpack_locale_component(&config[8..10], b'a');
        let country = unpack_locale_component(&config[10..12], b'0');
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
        if config[18] != 0 {
            parts.push(format!("input_flags={}", config[18]));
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
        let minor = u16::from_le_bytes([config[26], config[27]]);
        if sdk != 0 {
            parts.push(format!("sdk={sdk}"));
        }
        if minor != 0 {
            parts.push(format!("minor_sdk={minor}"));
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

fn unpack_locale_component(bytes: &[u8], base: u8) -> String {
    if bytes.len() >= 2 && bytes[0] & 0x80 != 0 {
        // Packed three-letter language or region code (see AOSP
        // unpackLanguageOrRegion): bits are spread across both bytes.
        let first = bytes[1] & 0x1f;
        let second = ((bytes[1] & 0xe0) >> 5) + ((bytes[0] & 0x03) << 3);
        let third = (bytes[0] & 0x7c) >> 2;
        [first, second, third]
            .into_iter()
            .map(|value| char::from(value.saturating_add(base)))
            .collect()
    } else {
        config_bytes(bytes)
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
    let end = position
        .checked_add(4)
        .ok_or_else(|| "arsc: offset overflow".to_string())?;
    let data = bytes
        .get(position..end)
        .ok_or_else(|| "arsc: truncated u32".to_string())?;
    Ok(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/arsc.rs"]
mod tests;
