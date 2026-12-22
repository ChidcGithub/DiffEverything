use encoding_rs::{Encoding, UTF_8};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const MAGIC: u32 = 0x9504_12de;
const MAX_REVISION: u32 = 1;

/// Parse a GNU gettext `.mo` message catalog into a deterministic JSON model.
///
/// The catalog header (the empty msgid entry) is exposed as `headers`, while
/// regular entries are sorted by context/msgid/plural (with translations as a
/// tie-break for duplicate keys) so catalog ordering does not create noise.
/// Strings are decoded using the catalog's declared charset.
pub fn parse_mo(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 20 {
        return Err("truncated gettext header".to_string());
    }
    let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
    let little = if u32::from_le_bytes(magic) == MAGIC {
        true
    } else if u32::from_be_bytes(magic) == MAGIC {
        false
    } else {
        return Err("invalid gettext magic".to_string());
    };
    let revision = read_u32(bytes, 4, little)?;
    if revision > MAX_REVISION {
        return Err(format!("unsupported gettext revision {revision}"));
    }
    let count = read_u32(bytes, 8, little)? as usize;
    let originals_offset = read_u32(bytes, 12, little)? as usize;
    let translations_offset = read_u32(bytes, 16, little)? as usize;
    let table_size = count
        .checked_mul(8)
        .ok_or_else(|| "gettext string table overflow".to_string())?;
    let originals_end = originals_offset
        .checked_add(table_size)
        .ok_or_else(|| "gettext original table overflow".to_string())?;
    let translations_end = translations_offset
        .checked_add(table_size)
        .ok_or_else(|| "gettext translation table overflow".to_string())?;
    if originals_end > bytes.len() || translations_end > bytes.len() {
        return Err("truncated gettext string table".to_string());
    }

    let mut raw_entries = Vec::with_capacity(count);
    for index in 0..count {
        let original = read_table_entry(bytes, originals_offset, index, little)?;
        let translation = read_table_entry(bytes, translations_offset, index, little)?;
        raw_entries.push((original, translation));
    }

    // The header is the entry with an empty msgid. Parse it first so we can
    // decode every other string with the declared charset.
    let mut headers = BTreeMap::new();
    let mut charset_label = "utf-8".to_string();
    let mut encoding = UTF_8;
    let mut header_index = None;
    for (index, (original, translation)) in raw_entries.iter().enumerate() {
        if original.is_empty() {
            let header_text = decode_bytes(strip_utf8_bom(translation), UTF_8);
            headers = parse_headers(&header_text);
            if let Some(label) = declared_charset(&headers) {
                let normalized = label.to_ascii_lowercase();
                if let Some(resolved) = Encoding::for_label(normalized.as_bytes()) {
                    encoding = resolved;
                    charset_label = normalized;
                }
            }
            header_index = Some(index);
            break;
        }
    }
    if let Some(index) = header_index {
        let header_text = decode_bytes(strip_utf8_bom(raw_entries[index].1), encoding);
        headers = parse_headers(&header_text);
    }

    let mut messages = Vec::with_capacity(raw_entries.len());
    for (original, translation) in &raw_entries {
        if original.is_empty() {
            continue;
        }
        let original = decode_bytes(original, encoding);
        let translation = decode_bytes(translation, encoding);
        let (context, original) = match original.split_once('\u{4}') {
            Some((context, original)) => (Some(context.to_string()), original),
            None => (None, original.as_str()),
        };
        let mut parts = original.split('\0');
        let msgid = parts.next().unwrap_or_default().to_string();
        let plural = parts.collect::<Vec<_>>().join("\u{0}");
        let msgstr: Vec<String> = translation.split('\0').map(str::to_string).collect();
        let mut message = Map::new();
        if let Some(context) = context {
            message.insert("context".to_string(), Value::String(context));
        }
        message.insert("msgid".to_string(), Value::String(msgid.clone()));
        if !plural.is_empty() {
            message.insert("msgid_plural".to_string(), Value::String(plural.clone()));
        }
        message.insert(
            "msgstr".to_string(),
            Value::Array(msgstr.iter().cloned().map(Value::String).collect()),
        );
        let key = format!(
            "{}\u{0}{}\u{0}{}",
            message.get("context").and_then(Value::as_str).unwrap_or(""),
            msgid,
            plural
        );
        messages.push((key, msgstr, Value::Object(message)));
    }
    messages.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));

    let headers_value = Value::Object(
        headers
            .into_iter()
            .map(|(key, value)| (key, Value::String(value)))
            .collect(),
    );
    Ok(json!({
        "format": "gettext",
        "revision": revision,
        "charset": charset_label,
        "headers": headers_value,
        "messages": messages.into_iter().map(|(_, _, value)| value).collect::<Vec<_>>(),
    }))
}

fn read_u32(bytes: &[u8], offset: usize, little: bool) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| "gettext integer offset overflow".to_string())?;
    let raw = bytes
        .get(offset..end)
        .ok_or_else(|| "truncated gettext integer".to_string())?;
    let value: [u8; 4] = raw
        .try_into()
        .map_err(|_| "truncated gettext integer".to_string())?;
    Ok(if little {
        u32::from_le_bytes(value)
    } else {
        u32::from_be_bytes(value)
    })
}

fn read_table_entry(
    bytes: &[u8],
    table_offset: usize,
    index: usize,
    little: bool,
) -> Result<&[u8], String> {
    let index_offset = index
        .checked_mul(8)
        .ok_or_else(|| "gettext string table overflow".to_string())?;
    let entry = table_offset
        .checked_add(index_offset)
        .ok_or_else(|| "gettext string table overflow".to_string())?;
    let length = read_u32(bytes, entry, little)? as usize;
    let offset_field = entry
        .checked_add(4)
        .ok_or_else(|| "gettext string table overflow".to_string())?;
    let offset = read_u32(bytes, offset_field, little)? as usize;
    let end = offset
        .checked_add(length)
        .ok_or_else(|| "gettext string overflow".to_string())?;
    bytes
        .get(offset..end)
        .ok_or_else(|| "truncated gettext string".to_string())
}

fn strip_utf8_bom(data: &[u8]) -> &[u8] {
    data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(data)
}

fn decode_bytes(data: &[u8], encoding: &'static Encoding) -> String {
    let (text, _, _) = encoding.decode(data);
    text.into_owned()
}

fn parse_headers(text: &str) -> BTreeMap<String, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut headers = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if (line.starts_with(' ') || line.starts_with('\t'))
            && let Some(key) = current.as_deref()
        {
            let value = headers.entry(key.to_string()).or_insert_with(String::new);
            if !value.is_empty() {
                value.push('\n');
            }
            value.push_str(line.trim_start());
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            let key = key.to_string();
            headers.insert(key.clone(), value.trim().to_string());
            current = Some(key);
        }
    }
    headers
}

fn declared_charset(headers: &BTreeMap<String, String>) -> Option<String> {
    let content_type = headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("Content-Type"))
        .map(|(_, value)| value.as_str())?;
    for parameter in content_type.split(';') {
        let Some((name, value)) = parameter.split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("charset") {
            continue;
        }
        let label = value
            .trim()
            .trim_matches(|ch: char| ch == '"' || ch == '\\' || ch.is_whitespace());
        if !label.is_empty() {
            return Some(label.to_string());
        }
    }
    None
}

#[cfg(test)]
#[path = "../../tests/unit/diff/gettext.rs"]
mod tests;
