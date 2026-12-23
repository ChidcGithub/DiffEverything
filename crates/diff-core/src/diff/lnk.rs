//! Bounded parser for Windows Shell Link (`.lnk`, MS-SHLLINK) files.
//!
//! Parses the 76-byte ShellLinkHeader, LinkTargetIDList, LinkInfo, StringData
//! and ExtraData blocks with checked offsets and explicit caps. Known extra
//! blocks are summarized into deterministic JSON; unknown blocks retain their
//! signature, size and payload digest. Malformed or truncated input returns an
//! error so the engine falls back to a binary comparison.

use crate::diff::cfb::filetime_to_iso;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

const HEADER_SIZE: usize = 0x4C;
const LNK_CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];
const MAX_ID_LIST_ITEMS: usize = 4096;
const MAX_EXTRA_BLOCKS: usize = 1024;
const MAX_STRING_CHARS: usize = 65_535;
const MAX_LAYER_NAME_BYTES: usize = 64 * 1024;
const MAX_PROPERTY_STORES: usize = 256;
const MAX_PROPERTY_VALUES: usize = 4096;
const MAX_PROPERTY_STRING_BYTES: usize = 64 * 1024;
const MAX_PROPERTY_BLOB_BYTES: usize = 1024 * 1024;
const MAX_PROPERTY_VECTOR_ELEMENTS: usize = 4096;
const PROPERTY_STORE_VERSION: u32 = 0x5350_5331;
const USER_DEFINED_PROPERTY_FORMAT_ID: &str = "{D5CDD505-2E9C-101B-9397-08002B2CF9AE}";

const FLAG_HAS_LINK_TARGET_ID_LIST: u32 = 0x0000_0001;
const FLAG_HAS_LINK_INFO: u32 = 0x0000_0002;
const FLAG_HAS_NAME: u32 = 0x0000_0004;
const FLAG_HAS_RELATIVE_PATH: u32 = 0x0000_0008;
const FLAG_HAS_WORKING_DIR: u32 = 0x0000_0010;
const FLAG_HAS_ARGUMENTS: u32 = 0x0000_0020;
const FLAG_HAS_ICON_LOCATION: u32 = 0x0000_0040;
const FLAG_IS_UNICODE: u32 = 0x0000_0080;

const SIG_ENVIRONMENT: u32 = 0xA000_0001;
const SIG_CONSOLE: u32 = 0xA000_0002;
const SIG_TRACKER: u32 = 0xA000_0003;
const SIG_CONSOLE_FE: u32 = 0xA000_0004;
const SIG_SPECIAL_FOLDER: u32 = 0xA000_0005;
const SIG_DARWIN: u32 = 0xA000_0006;
const SIG_ICON_ENVIRONMENT: u32 = 0xA000_0007;
const SIG_SHIM: u32 = 0xA000_0008;
const SIG_PROPERTY_STORE: u32 = 0xA000_0009;
const SIG_KNOWN_FOLDER: u32 = 0xA000_000B;
const SIG_VISTA_AND_ABOVE_ID_LIST: u32 = 0xA000_000C;

/// Detection helper: ShellLinkHeader size and CLSID.
pub(crate) fn is_lnk_header(bytes: &[u8]) -> bool {
    read_u32(bytes, 0).is_some_and(|size| size as usize == HEADER_SIZE)
        && bytes.get(4..20) == Some(&LNK_CLSID[..])
}

fn read_u16(data: &[u8], pos: usize) -> Option<u16> {
    let end = pos.checked_add(2)?;
    let raw = data.get(pos..end)?;
    Some(u16::from_le_bytes([raw[0], raw[1]]))
}

fn read_u32(data: &[u8], pos: usize) -> Option<u32> {
    let end = pos.checked_add(4)?;
    let raw = data.get(pos..end)?;
    Some(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn read_i32(data: &[u8], pos: usize) -> Option<i32> {
    read_u32(data, pos).map(|value| value as i32)
}

fn read_u64(data: &[u8], pos: usize) -> Option<u64> {
    let end = pos.checked_add(8)?;
    let raw = data.get(pos..end)?;
    Some(u64::from_le_bytes([
        raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
    ]))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16le_z(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .map_while(|unit| if unit == 0 { None } else { Some(unit) })
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_ansi_z(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    bytes[..end].iter().map(|&byte| char::from(byte)).collect()
}

fn decode_ansi_fixed(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    bytes[..end].iter().map(|&byte| char::from(byte)).collect()
}

fn format_guid(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 16 {
        return None;
    }
    let data1 = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let data2 = u16::from_le_bytes([bytes[4], bytes[5]]);
    let data3 = u16::from_le_bytes([bytes[6], bytes[7]]);
    Some(format!(
        "{{{data1:08X}-{data2:04X}-{data3:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    ))
}

fn link_flag_names(flags: u32) -> Vec<&'static str> {
    let mut names = Vec::new();
    for (bit, label) in [
        (0x0000_0001u32, "has-link-target-id-list"),
        (0x0000_0002, "has-link-info"),
        (0x0000_0004, "has-name"),
        (0x0000_0008, "has-relative-path"),
        (0x0000_0010, "has-working-dir"),
        (0x0000_0020, "has-arguments"),
        (0x0000_0040, "has-icon-location"),
        (0x0000_0080, "is-unicode"),
        (0x0000_0100, "force-no-link-info"),
        (0x0000_0200, "has-exp-string"),
        (0x0000_0400, "run-in-separate-process"),
        (0x0000_0800, "unused-1"),
        (0x0000_1000, "has-darwin-id"),
        (0x0000_2000, "run-as-user"),
        (0x0000_4000, "has-exp-icon"),
        (0x0000_8000, "no-pidl-alias"),
        (0x0001_0000, "unused-2"),
        (0x0002_0000, "run-with-shim-layer"),
        (0x0004_0000, "force-no-link-track"),
        (0x0008_0000, "enable-target-metadata"),
        (0x0010_0000, "disable-link-path-tracking"),
        (0x0020_0000, "disable-known-folder-tracking"),
        (0x0040_0000, "disable-known-folder-alias"),
        (0x0080_0000, "allow-link-to-link"),
        (0x0100_0000, "unalias-on-save"),
        (0x0200_0000, "prefer-environment-path"),
        (0x0400_0000, "keep-local-id-list-for-unc-target"),
    ] {
        if flags & bit != 0 {
            names.push(label);
        }
    }
    names
}

fn file_attribute_names(attributes: u32) -> Vec<&'static str> {
    let mut names = Vec::new();
    for (bit, label) in [
        (0x0001u32, "readonly"),
        (0x0002, "hidden"),
        (0x0004, "system"),
        (0x0010, "directory"),
        (0x0020, "archive"),
        (0x0080, "normal"),
        (0x0100, "temporary"),
        (0x0200, "sparse-file"),
        (0x0400, "reparse-point"),
        (0x0800, "compressed"),
        (0x1000, "offline"),
        (0x2000, "not-content-indexed"),
        (0x4000, "encrypted"),
    ] {
        if attributes & bit != 0 {
            names.push(label);
        }
    }
    names
}

fn show_command_label(value: u32) -> String {
    match value {
        1 => "normal".to_string(),
        3 => "maximized".to_string(),
        7 => "minimized".to_string(),
        other => format!("unknown-{other}"),
    }
}

fn vk_name(vk: u8) -> String {
    match vk {
        0x08 => "Backspace".to_string(),
        0x09 => "Tab".to_string(),
        0x0D => "Enter".to_string(),
        0x1B => "Escape".to_string(),
        0x20 => "Space".to_string(),
        0x21 => "PageUp".to_string(),
        0x22 => "PageDown".to_string(),
        0x23 => "End".to_string(),
        0x24 => "Home".to_string(),
        0x25 => "Left".to_string(),
        0x26 => "Up".to_string(),
        0x27 => "Right".to_string(),
        0x28 => "Down".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x30..=0x39 => char::from(vk).to_string(),
        0x41..=0x5A => char::from(vk).to_string(),
        0x70..=0x87 => format!("F{}", u16::from(vk) - 0x6F),
        other => format!("0x{other:02x}"),
    }
}

fn hotkey_json(raw: u16) -> Value {
    if raw == 0 {
        return Value::Null;
    }
    let vk = (raw & 0xFF) as u8;
    let modifiers = (raw >> 8) as u8;
    let mut modifier_names = Vec::new();
    if modifiers & 0x01 != 0 {
        modifier_names.push("shift");
    }
    if modifiers & 0x02 != 0 {
        modifier_names.push("control");
    }
    if modifiers & 0x04 != 0 {
        modifier_names.push("alt");
    }
    json!({
        "raw": raw,
        "virtual_key": vk,
        "key": vk_name(vk),
        "modifiers": modifier_names,
    })
}

fn cstr_ansi_at(data: &[u8], offset: usize) -> Result<Option<String>, String> {
    if offset == 0 {
        return Ok(None);
    }
    if offset > data.len() {
        return Err("lnk: ANSI string offset out of range".to_string());
    }
    Ok(Some(decode_ansi_z(&data[offset..])))
}

fn cstr_utf16_at(data: &[u8], offset: usize) -> Result<Option<String>, String> {
    if offset == 0 {
        return Ok(None);
    }
    if offset > data.len() {
        return Err("lnk: Unicode string offset out of range".to_string());
    }
    let slice = data
        .get(offset..)
        .ok_or_else(|| "lnk: Unicode string offset out of range".to_string())?;
    let mut units = Vec::new();
    for pair in slice.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes(*pair);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    Ok(Some(String::from_utf16_lossy(&units)))
}

fn printable_ascii(bytes: &[u8], limit: usize) -> String {
    let mut out = String::new();
    for &byte in bytes.iter().take(limit) {
        if byte == 0 {
            break;
        }
        if byte.is_ascii_graphic() || byte == b' ' {
            out.push(char::from(byte));
        } else {
            break;
        }
    }
    out
}

fn ansi_z_at(data: &[u8], offset: usize) -> Option<(String, usize)> {
    let slice = data.get(offset..)?;
    let end = slice
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(slice.len());
    let consumed = if end < slice.len() { end + 1 } else { end };
    let text = slice[..end].iter().map(|&byte| char::from(byte)).collect();
    Some((text, consumed))
}

fn utf16le_z_at(data: &[u8], offset: usize) -> Option<(String, usize)> {
    let slice = data.get(offset..)?;
    let mut units = Vec::new();
    let mut consumed = 0usize;
    for pair in slice.as_chunks::<2>().0 {
        consumed += 2;
        let unit = u16::from_le_bytes(*pair);
        if unit == 0 {
            return Some((String::from_utf16_lossy(&units), consumed));
        }
        units.push(unit);
    }
    Some((String::from_utf16_lossy(&units), consumed))
}

fn dos_datetime_to_iso(raw: u32) -> Option<String> {
    let day = raw & 0x1F;
    let month = (raw >> 5) & 0x0F;
    let year = 1980 + ((raw >> 9) & 0x7F);
    let hour = (raw >> 16) & 0x1F;
    let minute = (raw >> 21) & 0x3F;
    let second = ((raw >> 25) & 0x1F) * 2;
    if !(1..=31).contains(&day)
        || !(1..=12).contains(&month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

fn cap_string(value: String, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn shell_item_kind(item_type: u8) -> &'static str {
    match item_type {
        0x1F => "file-entry",
        0x00 => "control-panel-cpl",
        0x01 => "control-panel-category",
        0x61 => "uri",
        0x70 | 0x71 => "control-panel",
        0x72 => "printers",
        0x73 => "common-places-folder",
        0x74 => "users-files-folder",
        _ => match item_type & 0x70 {
            0x20 => "volume",
            0x30 => "file-entry",
            0x40 => "network-location",
            _ => "unknown",
        },
    }
}

fn parse_file_entry_extension(payload: &[u8], offset: usize) -> Option<Value> {
    let header_end = offset.checked_add(8)?;
    if header_end > payload.len() {
        return None;
    }
    let extension_size = usize::from(read_u16(payload, offset)?);
    let version = read_u16(payload, offset.checked_add(2)?)?;
    let signature = read_u32(payload, offset.checked_add(4)?)?;
    if signature != 0xBEEF_0004 || extension_size < 8 {
        return None;
    }
    let declared_end = offset.checked_add(extension_size)?;
    let truncated = declared_end > payload.len();
    let ext_end = declared_end.min(payload.len());
    let ext = payload.get(offset..ext_end)?;
    let mut extension = Map::new();
    extension.insert("size".to_string(), Value::from(extension_size as u64));
    extension.insert("version".to_string(), Value::from(version));
    extension.insert(
        "signature_hex".to_string(),
        Value::String(format!("0x{signature:08x}")),
    );
    extension.insert("truncated".to_string(), Value::Bool(truncated));
    let creation_raw = read_u32(ext, 8);
    let access_raw = read_u32(ext, 12);
    if let Some(raw) = creation_raw {
        extension.insert("creation_date_raw".to_string(), Value::from(raw));
        extension.insert(
            "creation_date".to_string(),
            dos_datetime_to_iso(raw)
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
    }
    if let Some(raw) = access_raw {
        extension.insert("last_access_date_raw".to_string(), Value::from(raw));
        extension.insert(
            "last_access_date".to_string(),
            dos_datetime_to_iso(raw)
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
    }
    if let Some(long_name_offset) = read_u16(ext, 16).map(usize::from)
        && long_name_offset > 0
        && let Some((long_name, _)) = utf16le_z_at(ext, long_name_offset)
    {
        extension.insert(
            "long_name".to_string(),
            Value::String(cap_string(long_name, 1024)),
        );
    }
    if version >= 3 {
        let offset_pos = if version >= 7 { 36usize } else { 18usize };
        if let Some(localized_offset) = read_u16(ext, offset_pos).map(usize::from)
            && localized_offset > 0
        {
            let localized = if version >= 7 {
                utf16le_z_at(ext, localized_offset).map(|(name, _)| name)
            } else {
                ansi_z_at(ext, localized_offset).map(|(name, _)| name)
            };
            if let Some(localized) = localized {
                extension.insert(
                    "localized_name".to_string(),
                    Value::String(cap_string(localized, 1024)),
                );
            }
        }
    }
    if version >= 7
        && let Some(file_reference) = ext.get(20..28)
    {
        extension.insert(
            "file_reference_hex".to_string(),
            Value::String(hex_lower(file_reference)),
        );
        let mut entry_index = 0u64;
        for (index, byte) in file_reference.iter().take(6).enumerate() {
            entry_index |= u64::from(*byte) << (index * 8);
        }
        let sequence_number = u16::from_le_bytes([file_reference[6], file_reference[7]]);
        extension.insert("mft_entry_index".to_string(), Value::from(entry_index));
        extension.insert(
            "mft_sequence_number".to_string(),
            Value::from(u32::from(sequence_number)),
        );
    }
    Some(Value::Object(extension))
}

fn summarize_file_entry_item(item: &mut Map<String, Value>, payload: &[u8]) {
    let item_type = payload.first().copied().unwrap_or(0);
    let entry_kind = if item_type & 0x01 != 0 {
        "directory"
    } else if item_type & 0x02 != 0 {
        "file"
    } else {
        "unknown"
    };
    item.insert(
        "entry_kind".to_string(),
        Value::String(entry_kind.to_string()),
    );
    item.insert(
        "file_entry_flags".to_string(),
        Value::from(u32::from(item_type & 0x0F)),
    );
    if let Some(attrs) = read_u16(payload, 10) {
        item.insert("file_attributes".to_string(), Value::from(u32::from(attrs)));
        item.insert(
            "file_attribute_names".to_string(),
            Value::Array(
                file_attribute_names(u32::from(attrs))
                    .into_iter()
                    .map(|name| Value::String(name.to_string()))
                    .collect(),
            ),
        );
    }
    if let Some(size) = read_u32(payload, 2) {
        item.insert("file_size".to_string(), Value::from(size));
    }
    if let Some(modified) = read_u32(payload, 6) {
        item.insert("modified_date_raw".to_string(), Value::from(modified));
        item.insert(
            "modified_date".to_string(),
            dos_datetime_to_iso(modified)
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
    }
    if payload.len() < 13 {
        return;
    }
    let unicode = item_type & 0x70 == 0x30 && item_type & 0x04 != 0;
    let parsed_name = if unicode {
        utf16le_z_at(payload, 12)
    } else {
        ansi_z_at(payload, 12)
    };
    let Some((raw_name, consumed)) = parsed_name else {
        return;
    };
    let name = cap_string(raw_name, 256);
    if !name.is_empty() {
        item.insert("name".to_string(), Value::String(name));
    }
    item.insert(
        "name_encoding".to_string(),
        Value::String(if unicode { "unicode" } else { "ansi" }.to_string()),
    );
    let name_end = 12usize.saturating_add(consumed);
    let mut extension = parse_file_entry_extension(payload, name_end);
    if extension.is_none() && !unicode {
        extension = parse_file_entry_extension(payload, name_end.saturating_add(1));
    }
    if extension.is_none()
        && payload.len() >= 2
        && let Some(pointer) = read_u16(payload, payload.len() - 2).map(usize::from)
        && pointer >= 2
    {
        extension = parse_file_entry_extension(payload, pointer - 2);
    }
    if let Some(extension) = extension {
        item.insert("extension".to_string(), extension);
    }
}

fn summarize_volume_item(item: &mut Map<String, Value>, payload: &[u8], item_type: u8) {
    item.insert(
        "volume_flags".to_string(),
        Value::from(u32::from(item_type & 0x0F)),
    );
    let has_name = item_type & 0x01 != 0;
    item.insert("has_name".to_string(), Value::Bool(has_name));
    if has_name {
        if let Some((name, _)) = ansi_z_at(payload, 1) {
            let name = cap_string(name, 256);
            if !name.is_empty() {
                item.insert("volume_name".to_string(), Value::String(name));
            }
        }
        if let Some(value) = read_u16(payload, 21) {
            item.insert("unknown_u16".to_string(), Value::from(u32::from(value)));
        }
        if let Some(guid) = payload.get(23..39).and_then(format_guid) {
            item.insert("volume_guid".to_string(), Value::String(guid));
        }
    } else if let Some(guid) = payload.get(2..18).and_then(format_guid) {
        item.insert("volume_guid".to_string(), Value::String(guid));
    }
}

fn network_type_label(value: u8) -> &'static str {
    match value {
        0x01 => "domain-workgroup",
        0x02 => "server",
        0x03 => "share",
        0x06 => "microsoft-windows-network",
        0x07 => "entire-network",
        0x0D => "network-places-generic",
        0x0E => "network-places-server",
        _ => "other",
    }
}

fn summarize_network_item(item: &mut Map<String, Value>, payload: &[u8], item_type: u8) {
    let network_type = item_type & 0x0F;
    item.insert(
        "network_type".to_string(),
        Value::from(u32::from(network_type)),
    );
    item.insert(
        "network_type_label".to_string(),
        Value::String(network_type_label(network_type).to_string()),
    );
    let content_flags = payload.get(2).copied().unwrap_or(0);
    item.insert(
        "content_flags".to_string(),
        Value::from(u32::from(content_flags)),
    );
    let mut names = Vec::new();
    if content_flags & 0x80 != 0 {
        names.push("has-description");
    }
    if content_flags & 0x40 != 0 {
        names.push("has-comments");
    }
    item.insert(
        "content_flag_names".to_string(),
        Value::Array(
            names
                .into_iter()
                .map(|name| Value::String(name.to_string()))
                .collect(),
        ),
    );
    let Some((location, consumed)) = ansi_z_at(payload, 3) else {
        return;
    };
    let location = cap_string(location, 1024);
    item.insert("location".to_string(), Value::String(location));
    let mut position = 3usize.saturating_add(consumed);
    if content_flags & 0x80 != 0
        && let Some((description, consumed)) = ansi_z_at(payload, position)
    {
        item.insert(
            "description".to_string(),
            Value::String(cap_string(description, 1024)),
        );
        position = position.saturating_add(consumed);
    }
    if content_flags & 0x40 != 0
        && let Some((comments, _)) = ansi_z_at(payload, position)
    {
        item.insert(
            "comments".to_string(),
            Value::String(cap_string(comments, 1024)),
        );
    }
}

fn summarize_id_item(index: usize, payload: &[u8]) -> Value {
    let item_type = payload.first().copied().unwrap_or(0);
    let mut item = Map::new();
    item.insert("index".to_string(), Value::from(index as u64));
    item.insert("size".to_string(), Value::from(payload.len() as u64));
    item.insert("type".to_string(), Value::from(item_type));
    item.insert(
        "type_label".to_string(),
        Value::String(if item_type == 0x1F {
            "file-entry".to_string()
        } else {
            format!("0x{item_type:02x}")
        }),
    );
    item.insert(
        "kind".to_string(),
        Value::String(shell_item_kind(item_type).to_string()),
    );
    item.insert(
        "payload_sha256".to_string(),
        Value::String(sha256_hex(payload)),
    );
    if item_type == 0x1F || item_type & 0x70 == 0x30 {
        summarize_file_entry_item(&mut item, payload);
    } else if item_type & 0x70 == 0x20 {
        summarize_volume_item(&mut item, payload, item_type);
        if payload.len() > 1 {
            let preview = printable_ascii(&payload[1..], 64);
            if !preview.is_empty() {
                item.insert("text_preview".to_string(), Value::String(preview));
            }
        }
    } else if item_type & 0x70 == 0x40 {
        summarize_network_item(&mut item, payload, item_type);
        if payload.len() > 1 {
            let preview = printable_ascii(&payload[1..], 64);
            if !preview.is_empty() {
                item.insert("text_preview".to_string(), Value::String(preview));
            }
        }
    } else if payload.len() > 1 {
        let preview = printable_ascii(&payload[1..], 64);
        if !preview.is_empty() {
            item.insert("text_preview".to_string(), Value::String(preview));
        }
    }
    Value::Object(item)
}

fn parse_id_list(data: &[u8]) -> Result<Value, String> {
    let mut position = 0usize;
    let mut items = Vec::new();
    let mut terminal = false;
    while position < data.len() {
        let size = read_u16(data, position)
            .ok_or_else(|| "lnk: truncated ID list item size".to_string())?
            as usize;
        if size == 0 {
            terminal = true;
            position += 2;
            break;
        }
        if size < 2 {
            return Err("lnk: invalid ID list item size".to_string());
        }
        let end = position
            .checked_add(size)
            .ok_or_else(|| "lnk: ID list item size overflow".to_string())?;
        if end > data.len() {
            return Err("lnk: truncated ID list item".to_string());
        }
        if items.len() >= MAX_ID_LIST_ITEMS {
            return Err("lnk: ID list item count exceeds limit".to_string());
        }
        let payload = data
            .get(position + 2..end)
            .ok_or_else(|| "lnk: truncated ID list item payload".to_string())?;
        items.push(summarize_id_item(items.len(), payload));
        position = end;
    }
    Ok(json!({
        "size": data.len() as u64,
        "item_count": items.len(),
        "terminal_id": terminal,
        "trailing_bytes": data.len().saturating_sub(position) as u64,
        "sha256": sha256_hex(data),
        "items": items,
    }))
}

fn drive_type_label(value: u32) -> &'static str {
    match value {
        0 => "unknown",
        1 => "no-root-directory",
        2 => "removable",
        3 => "fixed",
        4 => "remote",
        5 => "cd-rom",
        6 => "ramdisk",
        _ => "other",
    }
}

fn parse_volume_id(link_info: &[u8], offset: usize) -> Result<Value, String> {
    let volume = link_info
        .get(offset..)
        .ok_or_else(|| "lnk: volume ID offset out of range".to_string())?;
    let size =
        read_u32(volume, 0).ok_or_else(|| "lnk: truncated volume ID size".to_string())? as usize;
    if size < 0x10 || size > volume.len() {
        return Err("lnk: invalid volume ID size".to_string());
    }
    let volume = &volume[..size];
    let drive_type = read_u32(volume, 4).unwrap_or(0);
    let serial = read_u32(volume, 8).unwrap_or(0);
    let label_offset = read_u32(volume, 12).unwrap_or(0) as usize;
    let mut label = None;
    if label_offset == 0x14 {
        let unicode_offset = read_u32(volume, 16).unwrap_or(0) as usize;
        if unicode_offset > 0 && unicode_offset < volume.len() {
            label = cstr_utf16_at(volume, unicode_offset)?;
        }
    } else if label_offset > 0 && label_offset < volume.len() {
        label = cstr_ansi_at(volume, label_offset)?;
    }
    Ok(json!({
        "size": size as u64,
        "drive_type": drive_type,
        "drive_type_label": drive_type_label(drive_type),
        "drive_serial_number": serial,
        "drive_serial_hex": format!("0x{serial:08x}"),
        "label": label,
    }))
}

fn parse_network_link(link_info: &[u8], offset: usize) -> Result<Value, String> {
    let network = link_info
        .get(offset..)
        .ok_or_else(|| "lnk: network link offset out of range".to_string())?;
    let size = read_u32(network, 0).ok_or_else(|| "lnk: truncated network link size".to_string())?
        as usize;
    if size < 0x14 || size > network.len() {
        return Err("lnk: invalid network link size".to_string());
    }
    let network = &network[..size];
    let flags = read_u32(network, 4).unwrap_or(0);
    let net_name_offset = read_u32(network, 8).unwrap_or(0) as usize;
    let device_name_offset = read_u32(network, 12).unwrap_or(0) as usize;
    let provider_type = read_u32(network, 16).unwrap_or(0);
    let mut net_name = None;
    let mut device_name = None;
    let mut net_name_unicode = None;
    let mut device_name_unicode = None;
    if net_name_offset > 0x14 && network.len() >= 0x1C {
        let unicode_net = read_u32(network, 20).unwrap_or(0) as usize;
        let unicode_device = read_u32(network, 24).unwrap_or(0) as usize;
        if unicode_net > 0 && unicode_net < network.len() {
            net_name_unicode = cstr_utf16_at(network, unicode_net)?;
        }
        if unicode_device > 0 && unicode_device < network.len() {
            device_name_unicode = cstr_utf16_at(network, unicode_device)?;
        }
    }
    if net_name_offset >= 0x14 && net_name_offset < network.len() {
        net_name = cstr_ansi_at(network, net_name_offset)?;
    }
    if device_name_offset > 0 && device_name_offset < network.len() {
        device_name = cstr_ansi_at(network, device_name_offset)?;
    }
    let resolved_net = net_name_unicode
        .clone()
        .filter(|value| !value.is_empty())
        .or_else(|| net_name.clone());
    let resolved_device = device_name_unicode
        .clone()
        .filter(|value| !value.is_empty())
        .or_else(|| device_name.clone());
    let mut flags_names = Vec::new();
    if flags & 0x1 != 0 {
        flags_names.push("valid-device");
    }
    if flags & 0x2 != 0 {
        flags_names.push("valid-network-type");
    }
    Ok(json!({
        "size": size as u64,
        "flags": flags,
        "flag_names": flags_names,
        "network_provider_type": provider_type,
        "network_provider_type_hex": format!("0x{provider_type:08x}"),
        "net_name": resolved_net,
        "device_name": resolved_device,
        "net_name_unicode": net_name_unicode,
        "device_name_unicode": device_name_unicode,
    }))
}

fn parse_link_info(bytes: &[u8], start: usize) -> Result<(Value, usize), String> {
    let size =
        read_u32(bytes, start).ok_or_else(|| "lnk: truncated LinkInfo size".to_string())? as usize;
    if size < 0x1C {
        return Err("lnk: invalid LinkInfo size".to_string());
    }
    let end = start
        .checked_add(size)
        .ok_or_else(|| "lnk: LinkInfo size overflow".to_string())?;
    if end > bytes.len() {
        return Err("lnk: truncated LinkInfo".to_string());
    }
    let link_info = &bytes[start..end];
    let header_size = read_u32(link_info, 4).unwrap_or(0) as usize;
    if header_size < 0x1C || header_size > size {
        return Err("lnk: invalid LinkInfo header size".to_string());
    }
    let flags = read_u32(link_info, 8).unwrap_or(0);
    let volume_offset = read_u32(link_info, 12).unwrap_or(0) as usize;
    let local_base_path_offset = read_u32(link_info, 16).unwrap_or(0) as usize;
    let network_offset = read_u32(link_info, 20).unwrap_or(0) as usize;
    let common_path_suffix_offset = read_u32(link_info, 24).unwrap_or(0) as usize;
    let mut local_base_path_unicode = None;
    let mut common_path_suffix_unicode = None;
    if header_size >= 0x24 {
        let local_unicode = read_u32(link_info, 28).unwrap_or(0) as usize;
        let suffix_unicode = read_u32(link_info, 32).unwrap_or(0) as usize;
        if local_unicode > 0 && local_unicode < link_info.len() {
            local_base_path_unicode = cstr_utf16_at(link_info, local_unicode)?;
        }
        if suffix_unicode > 0 && suffix_unicode < link_info.len() {
            common_path_suffix_unicode = cstr_utf16_at(link_info, suffix_unicode)?;
        }
    }
    let local_base_path = if local_base_path_offset > 0 && local_base_path_offset < link_info.len()
    {
        cstr_ansi_at(link_info, local_base_path_offset)?
    } else {
        None
    };
    let common_path_suffix =
        if common_path_suffix_offset > 0 && common_path_suffix_offset < link_info.len() {
            cstr_ansi_at(link_info, common_path_suffix_offset)?
        } else {
            None
        };
    let resolved_local = local_base_path_unicode
        .clone()
        .filter(|value| !value.is_empty())
        .or_else(|| local_base_path.clone());
    let resolved_suffix = common_path_suffix_unicode
        .clone()
        .filter(|value| !value.is_empty())
        .or_else(|| common_path_suffix.clone());
    let volume_id = if flags & 0x1 != 0 && volume_offset > 0 && volume_offset < link_info.len() {
        Some(parse_volume_id(link_info, volume_offset)?)
    } else {
        None
    };
    let network_link = if flags & 0x2 != 0 && network_offset > 0 && network_offset < link_info.len()
    {
        Some(parse_network_link(link_info, network_offset)?)
    } else {
        None
    };
    let mut flag_names = Vec::new();
    if flags & 0x1 != 0 {
        flag_names.push("volume-id-and-local-base-path");
    }
    if flags & 0x2 != 0 {
        flag_names.push("common-network-relative-link-and-path-suffix");
    }
    Ok((
        json!({
            "size": size as u64,
            "header_size": header_size as u64,
            "flags": flags,
            "flag_names": flag_names,
            "local_base_path": resolved_local,
            "common_path_suffix": resolved_suffix,
            "local_base_path_ansi": local_base_path,
            "common_path_suffix_ansi": common_path_suffix,
            "local_base_path_unicode": local_base_path_unicode,
            "common_path_suffix_unicode": common_path_suffix_unicode,
            "volume_id": volume_id,
            "common_network_relative_link": network_link,
        }),
        end,
    ))
}

fn parse_counted_string(
    bytes: &[u8],
    position: &mut usize,
    unicode: bool,
) -> Result<String, String> {
    let count = read_u16(bytes, *position)
        .ok_or_else(|| "lnk: truncated StringData count".to_string())? as usize;
    *position += 2;
    let byte_len = if unicode {
        count
            .checked_mul(2)
            .ok_or_else(|| "lnk: StringData length overflow".to_string())?
    } else {
        count
    };
    if count > MAX_STRING_CHARS {
        return Err("lnk: StringData count exceeds limit".to_string());
    }
    let end = position
        .checked_add(byte_len)
        .ok_or_else(|| "lnk: StringData offset overflow".to_string())?;
    let raw = bytes
        .get(*position..end)
        .ok_or_else(|| "lnk: truncated StringData".to_string())?;
    *position = end;
    Ok(if unicode {
        decode_utf16le(raw)
    } else {
        raw.iter().map(|&byte| char::from(byte)).collect()
    })
}

fn target_environment_path(block: &[u8]) -> Value {
    let ansi = block.get(8..268).map(decode_ansi_fixed).unwrap_or_default();
    let unicode = block
        .get(268..788)
        .map(decode_utf16le_z)
        .unwrap_or_default();
    let resolved = if !unicode.is_empty() {
        unicode.clone()
    } else {
        ansi.clone()
    };
    json!({
        "target_ansi": ansi,
        "target_unicode": unicode,
        "target": resolved,
        "truncated": block.len() < 788,
    })
}

fn property_bytes(data: &[u8], pos: usize, len: usize, end: usize) -> Result<&[u8], String> {
    let stop = pos
        .checked_add(len)
        .ok_or_else(|| "lnk: property value size overflow".to_string())?;
    if stop > end || stop > data.len() {
        return Err("lnk: truncated property value".to_string());
    }
    data.get(pos..stop)
        .ok_or_else(|| "lnk: truncated property value".to_string())
}

fn property_type_name(type_id: u16) -> String {
    let (prefix, base) = if type_id & 0x1000 != 0 {
        ("VT_VECTOR_", type_id & 0x0FFF)
    } else if type_id & 0x2000 != 0 {
        ("VT_ARRAY_", type_id & 0x0FFF)
    } else {
        ("VT_", type_id)
    };
    let suffix = match base {
        0x0000 => "EMPTY",
        0x0001 => "NULL",
        0x0002 => "I2",
        0x0003 => "I4",
        0x0004 => "R4",
        0x0005 => "R8",
        0x0006 => "CY",
        0x0007 => "DATE",
        0x0008 => "BSTR",
        0x000A => "ERROR",
        0x000B => "BOOL",
        0x000E => "DECIMAL",
        0x0010 => "I1",
        0x0011 => "UI1",
        0x0012 => "UI2",
        0x0013 => "UI4",
        0x0014 => "I8",
        0x0015 => "UI8",
        0x0016 => "INT",
        0x0017 => "UINT",
        0x001E => "LPSTR",
        0x001F => "LPWSTR",
        0x0040 => "FILETIME",
        0x0041 => "BLOB",
        0x0042 => "STREAM",
        0x0043 => "STORAGE",
        0x0044 => "STREAMED_OBJECT",
        0x0045 => "STORED_OBJECT",
        0x0046 => "BLOB_OBJECT",
        0x0047 => "CF",
        0x0048 => "CLSID",
        0x0049 => "VERSIONED_STREAM",
        _ => return format!("0x{type_id:04X}"),
    };
    format!("{prefix}{suffix}")
}

fn property_float_value(value: f64) -> Value {
    if value.is_nan() {
        Value::String("NaN".to_string())
    } else if value == f64::INFINITY {
        Value::String("Infinity".to_string())
    } else if value == f64::NEG_INFINITY {
        Value::String("-Infinity".to_string())
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(value.to_string()))
    }
}

fn decode_property_value_at(
    data: &[u8],
    pos: usize,
    end: usize,
    type_id: u16,
    depth: usize,
) -> Result<(Value, usize), String> {
    if depth > 4 {
        return Err("lnk: property vector nesting exceeds limit".to_string());
    }
    if pos > end || end > data.len() {
        return Err("lnk: property value bounds out of range".to_string());
    }
    if type_id & 0x1000 != 0 || type_id & 0x2000 != 0 {
        if pos.checked_add(4).is_none_or(|stop| stop > end) {
            return Err("lnk: truncated property vector count".to_string());
        }
        let count = read_u32(data, pos)
            .ok_or_else(|| "lnk: truncated property vector count".to_string())?
            as usize;
        if count > MAX_PROPERTY_VECTOR_ELEMENTS {
            return Err("lnk: property vector count exceeds limit".to_string());
        }
        let element_type = type_id & 0x0FFF;
        let mut cursor = pos
            .checked_add(4)
            .ok_or_else(|| "lnk: property vector offset overflow".to_string())?;
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let (item, consumed) =
                decode_property_value_at(data, cursor, end, element_type, depth + 1)?;
            if consumed == 0 {
                return Err("lnk: zero-length property vector element".to_string());
            }
            cursor = cursor
                .checked_add(consumed)
                .ok_or_else(|| "lnk: property vector offset overflow".to_string())?;
            if cursor > end {
                return Err("lnk: property vector exceeds record".to_string());
            }
            items.push(item);
        }
        return Ok((
            Value::Array(items),
            cursor
                .checked_sub(pos)
                .ok_or_else(|| "lnk: property vector size underflow".to_string())?,
        ));
    }
    match type_id {
        0x0000 | 0x0001 => Ok((Value::Null, 0)),
        0x0002 => {
            let raw = property_bytes(data, pos, 2, end)?;
            Ok((
                Value::from(i64::from(i16::from_le_bytes([raw[0], raw[1]]))),
                2,
            ))
        }
        0x0003 | 0x0016 => {
            let raw = property_bytes(data, pos, 4, end)?;
            Ok((
                Value::from(i64::from(i32::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3],
                ]))),
                4,
            ))
        }
        0x0004 => {
            let raw = property_bytes(data, pos, 4, end)?;
            let value = f32::from_bits(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]));
            Ok((property_float_value(f64::from(value)), 4))
        }
        0x0005 | 0x0007 => {
            let raw = property_bytes(data, pos, 8, end)?;
            let bits = u64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]);
            Ok((property_float_value(f64::from_bits(bits)), 8))
        }
        0x0006 | 0x0014 => {
            let raw = property_bytes(data, pos, 8, end)?;
            Ok((
                Value::from(i64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ])),
                8,
            ))
        }
        0x0008 | 0x001E => {
            if pos.checked_add(4).is_none_or(|stop| stop > end) {
                return Err("lnk: truncated property string length".to_string());
            }
            let length = read_u32(data, pos)
                .ok_or_else(|| "lnk: truncated property string length".to_string())?
                as usize;
            if length > MAX_PROPERTY_STRING_BYTES {
                return Err("lnk: property string exceeds limit".to_string());
            }
            let start = pos
                .checked_add(4)
                .ok_or_else(|| "lnk: property string offset overflow".to_string())?;
            let raw = property_bytes(data, start, length, end)?;
            let value = cap_string(decode_ansi_z(raw), MAX_STRING_CHARS);
            Ok((Value::String(value), 4usize.saturating_add(length)))
        }
        0x000A => {
            let raw = property_bytes(data, pos, 4, end)?;
            let value = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            Ok((Value::String(format!("0x{value:08x}")), 4))
        }
        0x000B => {
            let raw = property_bytes(data, pos, 2, end)?;
            let value = i16::from_le_bytes([raw[0], raw[1]]) != 0;
            Ok((Value::Bool(value), 2))
        }
        0x0010 => {
            let raw = property_bytes(data, pos, 1, end)?;
            Ok((Value::from(i64::from(raw[0] as i8)), 1))
        }
        0x0011 => {
            let raw = property_bytes(data, pos, 1, end)?;
            Ok((Value::from(u64::from(raw[0])), 1))
        }
        0x0012 => {
            let raw = property_bytes(data, pos, 2, end)?;
            Ok((
                Value::from(u64::from(u16::from_le_bytes([raw[0], raw[1]]))),
                2,
            ))
        }
        0x0013 | 0x0017 => {
            let raw = property_bytes(data, pos, 4, end)?;
            Ok((
                Value::from(u64::from(u32::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3],
                ]))),
                4,
            ))
        }
        0x0015 => {
            let raw = property_bytes(data, pos, 8, end)?;
            Ok((
                Value::from(u64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ])),
                8,
            ))
        }
        0x001F => {
            if pos.checked_add(4).is_none_or(|stop| stop > end) {
                return Err("lnk: truncated property string length".to_string());
            }
            let units = read_u32(data, pos)
                .ok_or_else(|| "lnk: truncated property string length".to_string())?
                as usize;
            let byte_len = units
                .checked_mul(2)
                .ok_or_else(|| "lnk: property string length overflow".to_string())?;
            if byte_len > MAX_PROPERTY_STRING_BYTES {
                return Err("lnk: property string exceeds limit".to_string());
            }
            let start = pos
                .checked_add(4)
                .ok_or_else(|| "lnk: property string offset overflow".to_string())?;
            let raw = property_bytes(data, start, byte_len, end)?;
            let value = cap_string(decode_utf16le_z(raw), MAX_STRING_CHARS);
            Ok((Value::String(value), 4usize.saturating_add(byte_len)))
        }
        0x0040 => {
            let raw = property_bytes(data, pos, 8, end)?;
            let filetime = u64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]);
            Ok((
                filetime_to_iso(filetime)
                    .map(Value::String)
                    .unwrap_or(Value::Null),
                8,
            ))
        }
        0x0041..=0x0047 => {
            if pos.checked_add(4).is_none_or(|stop| stop > end) {
                return Err("lnk: truncated property blob length".to_string());
            }
            let length = read_u32(data, pos)
                .ok_or_else(|| "lnk: truncated property blob length".to_string())?
                as usize;
            if length > MAX_PROPERTY_BLOB_BYTES {
                return Err("lnk: property blob exceeds limit".to_string());
            }
            let start = pos
                .checked_add(4)
                .ok_or_else(|| "lnk: property blob offset overflow".to_string())?;
            let raw = property_bytes(data, start, length, end)?;
            let preview_len = raw.len().min(32);
            Ok((
                json!({
                    "size": raw.len() as u64,
                    "sha256": sha256_hex(raw),
                    "hex_preview": hex_lower(&raw[..preview_len]),
                }),
                4usize.saturating_add(length),
            ))
        }
        0x0048 => {
            let raw = property_bytes(data, pos, 16, end)?;
            Ok((
                format_guid(raw).map(Value::String).unwrap_or(Value::Null),
                16,
            ))
        }
        _ => {
            let slice = data
                .get(pos..end)
                .ok_or_else(|| "lnk: truncated property value".to_string())?;
            let preview_len = slice.len().min(32);
            Ok((
                json!({
                    "undecoded_type": type_id,
                    "size": slice.len() as u64,
                    "sha256": sha256_hex(slice),
                    "hex_preview": hex_lower(&slice[..preview_len]),
                }),
                slice.len(),
            ))
        }
    }
}

fn parse_property_store_payload(payload: &[u8]) -> Result<Vec<Value>, String> {
    if payload.len() < 4 {
        return Err("lnk: truncated property store header".to_string());
    }
    let store_size = read_u32(payload, 0)
        .ok_or_else(|| "lnk: truncated property store size".to_string())?
        as usize;
    if store_size < 4 {
        return Err("lnk: invalid property store size".to_string());
    }
    if store_size > payload.len() {
        return Err("lnk: property store size exceeds payload".to_string());
    }
    let mut offset = 4usize;
    let mut stores = Vec::new();
    let mut total_values = 0usize;
    while offset < store_size {
        if stores.len() >= MAX_PROPERTY_STORES {
            return Err("lnk: property storage count exceeds limit".to_string());
        }
        if offset.checked_add(4).is_none_or(|stop| stop > store_size) {
            return Err("lnk: truncated property storage size".to_string());
        }
        let storage_size = read_u32(payload, offset)
            .ok_or_else(|| "lnk: truncated property storage size".to_string())?
            as usize;
        if storage_size == 0 {
            break;
        }
        if storage_size < 24 {
            return Err("lnk: invalid property storage size".to_string());
        }
        let end = offset
            .checked_add(storage_size)
            .ok_or_else(|| "lnk: property storage size overflow".to_string())?;
        if end > store_size {
            return Err("lnk: property storage exceeds property store".to_string());
        }
        let version = read_u32(payload, offset + 4)
            .ok_or_else(|| "lnk: truncated property storage version".to_string())?;
        if version != PROPERTY_STORE_VERSION {
            return Err(format!(
                "lnk: unsupported property storage version 0x{version:08x}"
            ));
        }
        let format_id = payload
            .get(offset + 8..offset + 24)
            .and_then(format_guid)
            .unwrap_or_default();
        let string_names = format_id.eq_ignore_ascii_case(USER_DEFINED_PROPERTY_FORMAT_ID);
        let mut properties = Vec::new();
        let mut record_pos = offset + 24;
        while record_pos < end {
            let remaining = end - record_pos;
            if remaining < 4 {
                if payload[record_pos..end].iter().all(|&byte| byte == 0) {
                    break;
                }
                return Err("lnk: truncated property record".to_string());
            }
            let value_size = read_u32(payload, record_pos)
                .ok_or_else(|| "lnk: truncated property record size".to_string())?
                as usize;
            if value_size == 0 {
                break;
            }
            if value_size < 9 {
                return Err("lnk: invalid property record size".to_string());
            }
            let record_end = record_pos
                .checked_add(value_size)
                .ok_or_else(|| "lnk: property record size overflow".to_string())?;
            if record_end > end {
                return Err("lnk: property record exceeds property storage".to_string());
            }
            if total_values >= MAX_PROPERTY_VALUES {
                return Err("lnk: property value count exceeds limit".to_string());
            }
            let mut property = Map::new();

            let typed_start = if string_names {
                let name_size = read_u32(payload, record_pos + 4)
                    .ok_or_else(|| "lnk: truncated property name size".to_string())?
                    as usize;
                if name_size > MAX_PROPERTY_STRING_BYTES {
                    return Err("lnk: property name exceeds limit".to_string());
                }
                let name_start = record_pos
                    .checked_add(9)
                    .ok_or_else(|| "lnk: property name offset overflow".to_string())?;
                let name_end = name_start
                    .checked_add(name_size)
                    .ok_or_else(|| "lnk: property name size overflow".to_string())?;
                if name_end > record_end {
                    return Err("lnk: property name exceeds property record".to_string());
                }
                let name_bytes = payload
                    .get(name_start..name_end)
                    .ok_or_else(|| "lnk: truncated property name".to_string())?;
                let name = cap_string(decode_utf16le_z(name_bytes), 1024);
                property.insert("name".to_string(), Value::String(name));
                property.insert("name_size".to_string(), Value::from(name_size as u64));
                name_end
            } else {
                let id = read_u32(payload, record_pos + 4)
                    .ok_or_else(|| "lnk: truncated property id".to_string())?;
                property.insert("id".to_string(), Value::from(id));
                record_pos
                    .checked_add(9)
                    .ok_or_else(|| "lnk: typed property offset overflow".to_string())?
            };
            if typed_start
                .checked_add(4)
                .is_none_or(|stop| stop > record_end)
            {
                return Err("lnk: truncated typed property value".to_string());
            }
            let type_id = read_u16(payload, typed_start)
                .ok_or_else(|| "lnk: truncated property value type".to_string())?;
            let value_start = typed_start
                .checked_add(4)
                .ok_or_else(|| "lnk: property value offset overflow".to_string())?;
            let (value, consumed) =
                decode_property_value_at(payload, value_start, record_end, type_id, 0)?;
            property.insert("type".to_string(), Value::from(type_id));
            property.insert(
                "type_name".to_string(),
                Value::String(property_type_name(type_id)),
            );
            property.insert("value".to_string(), value);
            property.insert("value_bytes".to_string(), Value::from(consumed as u64));
            property.insert("size".to_string(), Value::from(value_size as u64));
            properties.push(Value::Object(property));
            total_values += 1;
            record_pos = record_end;
        }
        let mut storage = Map::new();
        storage.insert("size".to_string(), Value::from(storage_size as u64));
        storage.insert("version".to_string(), Value::from(version));
        storage.insert(
            "version_hex".to_string(),
            Value::String(format!("0x{version:08x}")),
        );
        storage.insert("format_id".to_string(), Value::String(format_id));
        storage.insert(
            "property_count".to_string(),
            Value::from(properties.len() as u64),
        );
        storage.insert("properties".to_string(), Value::Array(properties));
        stores.push(Value::Object(storage));
        offset = end;
    }
    Ok(stores)
}

fn summarize_extra_block(index: usize, signature: u32, block: &[u8]) -> Result<Value, String> {
    let payload = block
        .get(8..)
        .ok_or_else(|| "lnk: truncated extra data block".to_string())?;
    let mut map = Map::new();
    map.insert("index".to_string(), Value::from(index as u64));
    map.insert("signature".to_string(), Value::from(signature));
    map.insert(
        "signature_hex".to_string(),
        Value::String(format!("0x{signature:08x}")),
    );
    map.insert("size".to_string(), Value::from(block.len() as u64));
    map.insert(
        "payload_size".to_string(),
        Value::from(payload.len() as u64),
    );
    map.insert(
        "payload_sha256".to_string(),
        Value::String(sha256_hex(payload)),
    );
    let (name, details): (&str, Value) = match signature {
        SIG_ENVIRONMENT => (
            "EnvironmentVariableDataBlock",
            target_environment_path(block),
        ),
        SIG_DARWIN => ("DarwinDataBlock", target_environment_path(block)),
        SIG_ICON_ENVIRONMENT => ("IconEnvironmentDataBlock", target_environment_path(block)),
        SIG_CONSOLE => {
            let truncated = block.len() < 204;
            let face_name = block.get(44..108).map(decode_utf16le_z).unwrap_or_default();
            (
                "ConsoleDataBlock",
                json!({
                    "fill_attributes": read_u16(block, 8),
                    "popup_fill_attributes": read_u16(block, 10),
                    "screen_buffer_size": [read_u16(block, 12), read_u16(block, 14)],
                    "window_size": [read_u16(block, 16), read_u16(block, 18)],
                    "window_origin": [read_u16(block, 20), read_u16(block, 22)],
                    "font_size": read_u32(block, 32),
                    "font_family": read_u32(block, 36),
                    "font_weight": read_u32(block, 40),
                    "face_name": face_name,
                    "cursor_size": read_u32(block, 108),
                    "full_screen": read_u32(block, 112).map(|v| v != 0),
                    "quick_edit": read_u32(block, 116).map(|v| v != 0),
                    "insert_mode": read_u32(block, 120).map(|v| v != 0),
                    "auto_position": read_u32(block, 124).map(|v| v != 0),
                    "history_buffer_size": read_u32(block, 128),
                    "number_of_history_buffers": read_u32(block, 132),
                    "history_no_dup": read_u32(block, 136).map(|v| v != 0),
                    "color_table_sha256": block.get(140..204).map(sha256_hex),
                    "truncated": truncated,
                }),
            )
        }
        SIG_CONSOLE_FE => (
            "ConsoleFEDataBlock",
            json!({
                "code_page": read_u32(block, 8),
                "truncated": block.len() < 12,
            }),
        ),
        SIG_TRACKER => {
            let machine_id = block.get(16..32).map(decode_ansi_fixed).unwrap_or_default();
            let droid1 = block.get(32..48).and_then(format_guid);
            let droid2 = block.get(48..64).and_then(format_guid);
            (
                "TrackerDataBlock",
                json!({
                    "length": read_u32(block, 8),
                    "version": read_u32(block, 12),
                    "machine_id": machine_id,
                    "droid1": droid1,
                    "droid2": droid2,
                    "truncated": block.len() < 96,
                }),
            )
        }
        SIG_SPECIAL_FOLDER => (
            "SpecialFolderDataBlock",
            json!({
                "special_folder_id": read_u32(block, 8),
                "offset": read_u32(block, 12),
                "truncated": block.len() < 16,
            }),
        ),
        SIG_KNOWN_FOLDER => (
            "KnownFolderDataBlock",
            json!({
                "known_folder_id": block.get(8..24).and_then(format_guid),
                "offset": read_u32(block, 24),
                "truncated": block.len() < 28,
            }),
        ),
        SIG_SHIM => {
            let layer_bytes = block.get(8..).unwrap_or(&[]);
            let bounded = &layer_bytes[..layer_bytes.len().min(MAX_LAYER_NAME_BYTES)];
            (
                "ShimDataBlock",
                json!({
                    "layer_name": decode_utf16le_z(bounded),
                    "truncated": layer_bytes.len() > MAX_LAYER_NAME_BYTES,
                }),
            )
        }
        SIG_PROPERTY_STORE => match parse_property_store_payload(payload) {
            Ok(stores) => (
                "PropertyStoreDataBlock",
                json!({
                    "property_store_size": payload.len() as u64,
                    "sha256": sha256_hex(payload),
                    "hex_preview": hex_lower(&payload[..payload.len().min(32)]),
                    "decoded": true,
                    "store_count": stores.len() as u64,
                    "stores": stores,
                }),
            ),
            Err(error) => (
                "PropertyStoreDataBlock",
                json!({
                    "property_store_size": payload.len() as u64,
                    "sha256": sha256_hex(payload),
                    "hex_preview": hex_lower(&payload[..payload.len().min(32)]),
                    "decoded": false,
                    "decode_error": error,
                }),
            ),
        },
        SIG_VISTA_AND_ABOVE_ID_LIST => {
            let id_list = parse_id_list(payload)?;
            (
                "VistaAndAboveIDListDataBlock",
                json!({ "id_list": id_list }),
            )
        }
        _ => ("UnknownDataBlock", json!({})),
    };
    map.insert("block_name".to_string(), Value::String(name.to_string()));
    if let Value::Object(details) = details {
        for (key, value) in details {
            map.insert(key, value);
        }
    }
    Ok(Value::Object(map))
}

fn parse_extra_data(bytes: &[u8], start: usize) -> Result<Value, String> {
    let mut position = start;
    let mut blocks = Vec::new();
    let mut terminal = false;
    while position < bytes.len() {
        if blocks.len() >= MAX_EXTRA_BLOCKS {
            return Err("lnk: extra data block count exceeds limit".to_string());
        }
        let size = read_u32(bytes, position)
            .ok_or_else(|| "lnk: truncated extra data block size".to_string())?
            as usize;
        if size == 0 {
            terminal = true;
            position += 4;
            break;
        }
        if size < 8 {
            return Err("lnk: invalid extra data block size".to_string());
        }
        let end = position
            .checked_add(size)
            .ok_or_else(|| "lnk: extra data block size overflow".to_string())?;
        if end > bytes.len() {
            return Err("lnk: truncated extra data block".to_string());
        }
        let signature = read_u32(bytes, position + 4)
            .ok_or_else(|| "lnk: truncated extra data block signature".to_string())?;
        let block = &bytes[position..end];
        blocks.push(summarize_extra_block(blocks.len(), signature, block)?);
        position = end;
    }
    Ok(json!({
        "block_count": blocks.len(),
        "terminal_block": terminal,
        "trailing_bytes": bytes.len().saturating_sub(position) as u64,
        "blocks": blocks,
    }))
}

fn parse_lnk(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < HEADER_SIZE {
        return Err("lnk: truncated ShellLinkHeader".to_string());
    }
    if !is_lnk_header(bytes) {
        return Err("lnk: invalid ShellLinkHeader size or CLSID".to_string());
    }
    let flags = read_u32(bytes, 0x14).ok_or_else(|| "lnk: truncated header".to_string())?;
    let attributes = read_u32(bytes, 0x18).ok_or_else(|| "lnk: truncated header".to_string())?;
    let creation_time = read_u64(bytes, 0x1C).ok_or_else(|| "lnk: truncated header".to_string())?;
    let access_time = read_u64(bytes, 0x24).ok_or_else(|| "lnk: truncated header".to_string())?;
    let write_time = read_u64(bytes, 0x2C).ok_or_else(|| "lnk: truncated header".to_string())?;
    let file_size = read_u32(bytes, 0x34).ok_or_else(|| "lnk: truncated header".to_string())?;
    let icon_index = read_i32(bytes, 0x38).ok_or_else(|| "lnk: truncated header".to_string())?;
    let show_command = read_u32(bytes, 0x3C).ok_or_else(|| "lnk: truncated header".to_string())?;
    let hotkey = read_u16(bytes, 0x40).ok_or_else(|| "lnk: truncated header".to_string())?;
    let reserved1 = read_u16(bytes, 0x42).unwrap_or(0);
    let reserved2 = read_u32(bytes, 0x44).unwrap_or(0);
    let reserved3 = read_u32(bytes, 0x48).unwrap_or(0);
    let header = json!({
        "header_size": HEADER_SIZE,
        "clsid": format_guid(&bytes[4..20]).unwrap_or_default(),
        "flags": flags,
        "flag_names": link_flag_names(flags),
        "file_attributes": attributes,
        "file_attribute_names": file_attribute_names(attributes),
        "creation_time": filetime_to_iso(creation_time),
        "access_time": filetime_to_iso(access_time),
        "write_time": filetime_to_iso(write_time),
        "file_size": file_size,
        "icon_index": icon_index,
        "show_command": show_command,
        "show_command_label": show_command_label(show_command),
        "hotkey": hotkey_json(hotkey),
        "reserved1": reserved1,
        "reserved2": reserved2,
        "reserved3": reserved3,
    });
    let mut position = HEADER_SIZE;
    let target_id_list = if flags & FLAG_HAS_LINK_TARGET_ID_LIST != 0 {
        let list_size = read_u16(bytes, position)
            .ok_or_else(|| "lnk: truncated LinkTargetIDList size".to_string())?
            as usize;
        position += 2;
        let end = position
            .checked_add(list_size)
            .ok_or_else(|| "lnk: LinkTargetIDList size overflow".to_string())?;
        let data = bytes
            .get(position..end)
            .ok_or_else(|| "lnk: truncated LinkTargetIDList".to_string())?;
        position = end;
        Some(parse_id_list(data)?)
    } else {
        None
    };
    let link_info = if flags & FLAG_HAS_LINK_INFO != 0 {
        let (value, next) = parse_link_info(bytes, position)?;
        position = next;
        Some(value)
    } else {
        None
    };
    let mut strings = Map::new();
    let string_fields = [
        (FLAG_HAS_NAME, "name"),
        (FLAG_HAS_RELATIVE_PATH, "relative_path"),
        (FLAG_HAS_WORKING_DIR, "working_dir"),
        (FLAG_HAS_ARGUMENTS, "arguments"),
        (FLAG_HAS_ICON_LOCATION, "icon_location"),
    ];
    for (flag, key) in string_fields {
        if flags & flag != 0 {
            let value = parse_counted_string(bytes, &mut position, flags & FLAG_IS_UNICODE != 0)?;
            strings.insert(key.to_string(), Value::String(value));
        }
    }
    let string_data = Value::Object(strings);
    let extra_data = parse_extra_data(bytes, position)?;
    let extra_block_count = extra_data
        .get("block_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let id_list_item_count = target_id_list
        .as_ref()
        .and_then(|value| value.get("item_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Ok(json!({
        "format": "lnk",
        "header": header,
        "target_id_list": target_id_list,
        "link_info": link_info,
        "string_data_encoding": if flags & FLAG_IS_UNICODE != 0 { "unicode" } else { "ansi" },
        "strings": string_data,
        "extra_data": extra_data,
        "summary": {
            "id_list_item_count": id_list_item_count,
            "extra_block_count": extra_block_count,
            "has_link_info": link_info.is_some(),
            "has_unicode_strings": flags & FLAG_IS_UNICODE != 0,
        },
        "limitations": {
            "property_store": "serialized property store payloads are decoded with bounded typed property values; malformed payloads fall back to hashed metadata",
            "id_list": "ID list items expose bounded type/name/extension/volume/network summaries and payload digests",
        },
    }))
}

/// Parse a Windows Shell Link (`.lnk`) into a deterministic JSON model.
pub fn parse_lnk_file(bytes: &[u8]) -> Result<Value, String> {
    parse_lnk(bytes)
}

#[cfg(test)]
#[path = "../../tests/unit/diff/lnk.rs"]
mod tests;
