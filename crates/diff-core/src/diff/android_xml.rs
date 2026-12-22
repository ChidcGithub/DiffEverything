use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const RES_XML_TYPE: u16 = 0x0003;
const RES_STRING_POOL_TYPE: u16 = 0x0001;
const RES_XML_RESOURCE_MAP_TYPE: u16 = 0x0180;
const RES_XML_START_NAMESPACE_TYPE: u16 = 0x0100;
const RES_XML_END_NAMESPACE_TYPE: u16 = 0x0101;
const RES_XML_START_ELEMENT_TYPE: u16 = 0x0102;
const RES_XML_END_ELEMENT_TYPE: u16 = 0x0103;
const NO_INDEX: u32 = u32::MAX;
const MAX_XML_DEPTH: usize = 256;
const XML_NODE_HEADER_SIZE: usize = 16;
const MIN_ATTRIBUTE_SIZE: usize = 20;

struct NamespaceDecl {
    prefix_index: u32,
    uri_index: u32,
    prefix: String,
    uri: String,
}

struct OpenElement {
    element: Map<String, Value>,
}

/// Parse Android binary XML (`AndroidManifest.xml`) into a semantic tree.
///
/// Elements, namespaces and attributes are exposed as JSON; typed values are
/// formatted as strings so two manifests can be compared without depending on
/// the binary string-pool layout.
pub fn parse_android_xml(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 8 {
        return Err("invalid Android binary XML header".to_string());
    }
    let file_type = u16_at(bytes, 0)?;
    let file_header_size = u16_at(bytes, 2)? as usize;
    let file_size = u32_at(bytes, 4)? as usize;
    if file_type != RES_XML_TYPE || file_header_size < 8 || file_header_size > file_size {
        return Err("invalid Android binary XML header".to_string());
    }
    if file_size > bytes.len() {
        return Err("truncated Android binary XML chunk".to_string());
    }
    let data = &bytes[..file_size];
    let mut strings: Vec<String> = Vec::new();
    let mut resource_ids: Vec<u32> = Vec::new();
    let mut active_namespaces: Vec<NamespaceDecl> = Vec::new();
    let mut namespaces: BTreeMap<String, String> = BTreeMap::new();
    let mut stack: Vec<OpenElement> = Vec::new();
    let mut roots: Vec<Value> = Vec::new();

    let mut position = file_header_size;
    while position < data.len() {
        if data.len() - position < 8 {
            return Err("truncated Android binary XML chunk".to_string());
        }
        let chunk_type = u16_at(data, position)?;
        let chunk_header_size = u16_at(data, position + 2)? as usize;
        let size = u32_at(data, position + 4)? as usize;
        if chunk_header_size < 8 || size < chunk_header_size {
            return Err("invalid Android binary XML chunk header".to_string());
        }
        let end = position
            .checked_add(size)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| "truncated Android binary XML chunk".to_string())?;
        let chunk = &data[position..end];
        match chunk_type {
            RES_STRING_POOL_TYPE => {
                strings = parse_string_pool(chunk)?;
                resource_ids.clear();
            }
            RES_XML_RESOURCE_MAP_TYPE => {
                let body = chunk
                    .get(chunk_header_size..)
                    .ok_or_else(|| "invalid Android resource map".to_string())?;
                if body.len() % 4 != 0 {
                    return Err("invalid Android resource map".to_string());
                }
                let mut ids = Vec::with_capacity(body.len() / 4);
                for entry in body.as_chunks::<4>().0 {
                    ids.push(u32::from_le_bytes(*entry));
                }
                resource_ids = ids;
            }
            RES_XML_START_NAMESPACE_TYPE => {
                if chunk_header_size < XML_NODE_HEADER_SIZE || chunk.len() < 24 {
                    return Err("invalid Android namespace header".to_string());
                }
                let prefix_index = u32_at(chunk, 16)?;
                let uri_index = u32_at(chunk, 20)?;
                let prefix = string_ref(&strings, prefix_index);
                let uri = string_ref(&strings, uri_index);
                if !prefix.is_empty() && !uri.is_empty() {
                    namespaces.insert(prefix.to_string(), uri.to_string());
                }
                active_namespaces.push(NamespaceDecl {
                    prefix_index,
                    uri_index,
                    prefix: prefix.to_string(),
                    uri: uri.to_string(),
                });
            }
            RES_XML_END_NAMESPACE_TYPE => {
                if chunk_header_size < XML_NODE_HEADER_SIZE || chunk.len() < 24 {
                    return Err("invalid Android namespace header".to_string());
                }
                let prefix_index = u32_at(chunk, 16)?;
                let uri_index = u32_at(chunk, 20)?;
                let matching = active_namespaces
                    .iter()
                    .rposition(|namespace| {
                        namespace.prefix_index == prefix_index && namespace.uri_index == uri_index
                    })
                    .or_else(|| {
                        active_namespaces
                            .iter()
                            .rposition(|namespace| namespace.uri_index == uri_index)
                    });
                match matching {
                    Some(index) => {
                        active_namespaces.remove(index);
                    }
                    None => return Err("unbalanced Android XML namespace".to_string()),
                }
            }
            RES_XML_START_ELEMENT_TYPE => {
                if chunk_header_size < XML_NODE_HEADER_SIZE || chunk.len() < 36 {
                    return Err("invalid Android element header".to_string());
                }
                let ns_index = u32_at(chunk, 16)?;
                let name_index = u32_at(chunk, 20)?;
                let attribute_start = u16_at(chunk, 24)? as usize;
                let attribute_size = u16_at(chunk, 26)? as usize;
                let attribute_count = u16_at(chunk, 28)? as usize;
                let name = string_ref(&strings, name_index);
                if name.is_empty() {
                    return Err("Android element without a name".to_string());
                }
                if stack.len() >= MAX_XML_DEPTH {
                    return Err("Android XML nesting exceeds 256 levels".to_string());
                }
                let attributes_start = XML_NODE_HEADER_SIZE
                    .checked_add(attribute_start)
                    .ok_or_else(|| "invalid Android element attribute offset".to_string())?;
                if attribute_count > 0 {
                    if attribute_size < MIN_ATTRIBUTE_SIZE {
                        return Err("invalid Android attribute size".to_string());
                    }
                    let attribute_bytes = attribute_count
                        .checked_mul(attribute_size)
                        .ok_or_else(|| "Android attribute table overflow".to_string())?;
                    let attributes_end = attributes_start
                        .checked_add(attribute_bytes)
                        .ok_or_else(|| "Android attribute table overflow".to_string())?;
                    if attributes_end > chunk.len() {
                        return Err("truncated Android attribute".to_string());
                    }
                }
                let mut attributes = Map::new();
                for index in 0..attribute_count {
                    let offset = index
                        .checked_mul(attribute_size)
                        .and_then(|relative| attributes_start.checked_add(relative))
                        .ok_or_else(|| "Android attribute table overflow".to_string())?;
                    let attribute_ns = u32_at(chunk, offset)?;
                    let attribute_name_index = u32_at(chunk, offset + 4)?;
                    let raw_value = u32_at(chunk, offset + 8)?;
                    let value_size = u16_at(chunk, offset + 12)? as usize;
                    if value_size < 8 {
                        return Err("invalid Android attribute value size".to_string());
                    }
                    let data_type = chunk[offset + 15];
                    let data = u32_at(chunk, offset + 16)?;
                    let value = if raw_value == NO_INDEX {
                        typed_value(&strings, data_type, data)
                    } else {
                        match strings.get(raw_value as usize) {
                            Some(value) => value.clone(),
                            None => typed_value(&strings, data_type, data),
                        }
                    };
                    let key = attribute_key(
                        &strings,
                        &resource_ids,
                        &active_namespaces,
                        attribute_ns,
                        attribute_name_index,
                    )?;
                    attributes.insert(key, Value::String(value));
                }
                let mut element = Map::new();
                element.insert("name".to_string(), Value::String(name.to_string()));
                if ns_index != NO_INDEX {
                    element.insert(
                        "namespace".to_string(),
                        Value::String(string_ref(&strings, ns_index).to_string()),
                    );
                }
                element.insert("attributes".to_string(), Value::Object(attributes));
                element.insert("children".to_string(), Value::Array(Vec::new()));
                stack.push(OpenElement { element });
            }
            RES_XML_END_ELEMENT_TYPE => {
                if chunk_header_size < XML_NODE_HEADER_SIZE || chunk.len() < 24 {
                    return Err("invalid Android element header".to_string());
                }
                let ns_index = u32_at(chunk, 16)?;
                let name_index = u32_at(chunk, 20)?;
                let Some(open) = stack.pop() else {
                    return Err("unbalanced Android XML element".to_string());
                };
                let end_name = string_ref(&strings, name_index);
                let end_namespace = if ns_index == NO_INDEX {
                    ""
                } else {
                    string_ref(&strings, ns_index)
                };
                let open_name = open
                    .element
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let open_namespace = open
                    .element
                    .get("namespace")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if end_name != open_name || end_namespace != open_namespace {
                    return Err("mismatched Android XML end element".to_string());
                }
                if let Some(parent) = stack.last_mut() {
                    if let Some(children) = parent
                        .element
                        .get_mut("children")
                        .and_then(Value::as_array_mut)
                    {
                        children.push(Value::Object(open.element));
                    }
                } else {
                    roots.push(Value::Object(open.element));
                }
            }
            _ => {}
        }
        position = end;
    }

    if !stack.is_empty() {
        return Err("unclosed Android XML element".to_string());
    }
    let root = match roots.len() {
        0 => return Err("Android XML has no root element".to_string()),
        1 => roots
            .pop()
            .ok_or_else(|| "Android XML has no root element".to_string())?,
        _ => Value::Array(roots),
    };
    Ok(json!({
        "format": "android-xml",
        "namespaces": namespaces,
        "root": root,
    }))
}

fn attribute_key(
    strings: &[String],
    resource_ids: &[u32],
    active_namespaces: &[NamespaceDecl],
    namespace_index: u32,
    name_index: u32,
) -> Result<String, String> {
    let raw_name = string_ref(strings, name_index);
    let owned_name;
    let name = if raw_name.is_empty() {
        if let Some(id) = resource_ids.get(name_index as usize) {
            owned_name = format!("@0x{id:08x}");
            owned_name.as_str()
        } else {
            return Err("Android attribute without a name".to_string());
        }
    } else {
        raw_name
    };
    if namespace_index == NO_INDEX {
        return Ok(name.to_string());
    }
    let uri = string_ref(strings, namespace_index);
    if uri.is_empty() {
        return Ok(name.to_string());
    }
    let prefix = active_namespaces
        .iter()
        .rev()
        .find(|namespace| {
            !namespace.prefix.is_empty()
                && (namespace.uri_index == namespace_index || namespace.uri == uri)
        })
        .map(|namespace| namespace.prefix.as_str());
    let mut key =
        String::with_capacity(prefix.map_or(uri.len() + 2, |prefix| prefix.len() + 1) + name.len());
    if let Some(prefix) = prefix {
        key.push_str(prefix);
        key.push(':');
    } else {
        key.push('{');
        key.push_str(uri);
        key.push('}');
    }
    key.push_str(name);
    Ok(key)
}

fn parse_string_pool(chunk: &[u8]) -> Result<Vec<String>, String> {
    if chunk.len() < 28 {
        return Err("invalid Android string pool header".to_string());
    }
    let header_size = u16_at(chunk, 2)? as usize;
    if header_size < 28 || header_size > chunk.len() {
        return Err("invalid Android string pool header".to_string());
    }
    let string_count = u32_at(chunk, 8)? as usize;
    if string_count == 0 {
        return Ok(Vec::new());
    }
    let flags = u32_at(chunk, 16)?;
    let strings_start = u32_at(chunk, 20)? as usize;
    if strings_start < header_size || strings_start > chunk.len() {
        return Err("invalid Android string pool data offset".to_string());
    }
    let offsets_size = string_count
        .checked_mul(4)
        .ok_or_else(|| "Android string pool table overflow".to_string())?;
    let offsets_end = header_size
        .checked_add(offsets_size)
        .ok_or_else(|| "Android string pool table overflow".to_string())?;
    if offsets_end > strings_start {
        return Err("Android string pool table out of range".to_string());
    }
    let utf8 = flags & 0x100 != 0;
    let mut strings = Vec::with_capacity(string_count);
    for index in 0..string_count {
        let offset = u32_at(chunk, header_size + index * 4)? as usize;
        let start = strings_start
            .checked_add(offset)
            .ok_or_else(|| "Android string offset out of range".to_string())?;
        let data = chunk
            .get(start..)
            .ok_or_else(|| "Android string offset out of range".to_string())?;
        strings.push(if utf8 {
            decode_utf8_string(data)?
        } else {
            decode_utf16_string(data)?
        });
    }
    Ok(strings)
}

fn decode_utf8_string(data: &[u8]) -> Result<String, String> {
    let (_, first) = decode_length(data, 1)?;
    let remaining = data
        .get(first..)
        .ok_or_else(|| "truncated Android UTF-8 string".to_string())?;
    let (length, second) = decode_length(remaining, 1)?;
    let start = first + second;
    let end = start
        .checked_add(length)
        .filter(|end| *end <= data.len())
        .ok_or_else(|| "truncated Android UTF-8 string".to_string())?;
    let bytes = &data[start..end];
    Ok(match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    })
}

fn decode_utf16_string(data: &[u8]) -> Result<String, String> {
    let (length, start) = decode_length(data, 2)?;
    let byte_length = length
        .checked_mul(2)
        .ok_or_else(|| "truncated Android UTF-16 string".to_string())?;
    let end = start
        .checked_add(byte_length)
        .ok_or_else(|| "truncated Android UTF-16 string".to_string())?;
    let bytes = data
        .get(start..end)
        .ok_or_else(|| "truncated Android UTF-16 string".to_string())?;
    Ok(char::decode_utf16(
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair)),
    )
    .map(|value| value.unwrap_or('\u{fffd}'))
    .collect())
}

fn decode_length(data: &[u8], width: usize) -> Result<(usize, usize), String> {
    match width {
        1 => {
            let first = *data
                .first()
                .ok_or_else(|| "truncated Android string length".to_string())?;
            if first & 0x80 != 0 {
                let second = *data
                    .get(1)
                    .ok_or_else(|| "truncated Android string length".to_string())?;
                Ok((((usize::from(first & 0x7f)) << 8) | usize::from(second), 2))
            } else {
                Ok((usize::from(first), 1))
            }
        }
        2 => {
            let first = u16_at(data, 0)?;
            if first & 0x8000 != 0 {
                let second = u16_at(data, 2)?;
                Ok((
                    ((usize::from(first & 0x7fff)) << 16) | usize::from(second),
                    4,
                ))
            } else {
                Ok((usize::from(first), 2))
            }
        }
        _ => Err("invalid Android string width".to_string()),
    }
}

fn typed_value(strings: &[String], data_type: u8, data: u32) -> String {
    match data_type {
        0x00 => "null".to_string(),
        0x01 => format!("@0x{data:08x}"),
        0x02 => format!("?0x{data:08x}"),
        0x03 => string_ref(strings, data).to_string(),
        0x04 => f32::from_bits(data).to_string(),
        0x05 => format_complex_value(data, true),
        0x06 => format_complex_value(data, false),
        0x07 => format!("@dynamic/0x{data:08x}"),
        0x08 => format!("?dynamic/0x{data:08x}"),
        0x10 => (data as i32).to_string(),
        0x11 => format!("0x{data:x}"),
        0x12 => (data != 0).to_string(),
        0x1c..=0x1f => format!("#{data:08x}"),
        _ => format!("0x{data:08x}"),
    }
}

fn format_complex_value(data: u32, is_dimension: bool) -> String {
    const RADIX_MULTS: [f32; 4] = [
        1.0 / 256.0,
        1.0 / 32_768.0,
        1.0 / 8_388_608.0,
        1.0 / 2_147_483_648.0,
    ];
    const DIMENSION_UNITS: [&str; 8] = ["px", "dip", "sp", "pt", "in", "mm", "", ""];
    const FRACTION_UNITS: [&str; 8] = ["%", "%p", "", "", "", "", "", ""];

    let mantissa = (data & 0xffff_ff00) as i32;
    let radix = ((data >> 4) & 0x3) as usize;
    let unit = (data & 0xf) as usize;
    let mut value = mantissa as f32 * RADIX_MULTS[radix];
    let units = if is_dimension {
        &DIMENSION_UNITS
    } else {
        value *= 100.0;
        &FRACTION_UNITS
    };
    match units.get(unit) {
        Some(suffix) if !suffix.is_empty() => format!("{}{suffix}", format_decimal(value)),
        _ => {
            let label = if is_dimension {
                "dimension"
            } else {
                "fraction"
            };
            format!("{label}(0x{data:08x})")
        }
    }
}

fn format_decimal(value: f32) -> String {
    if value == 0.0 {
        "0".to_string()
    } else {
        value.to_string()
    }
}

fn string_ref(strings: &[String], index: u32) -> &str {
    strings
        .get(index as usize)
        .map(String::as_str)
        .unwrap_or("")
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| "truncated Android XML".to_string())?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| "truncated Android XML".to_string())?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| "truncated Android XML".to_string())?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| "truncated Android XML".to_string())?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/android_xml.rs"]
mod tests;
