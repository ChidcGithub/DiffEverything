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
        "payload_sha256".to_string(),
        Value::String(sha256_hex(payload)),
    );
    if item_type == 0x1F && payload.len() >= 13 {
        let name = decode_ansi_z(&payload[12..]);
        let name: String = name.chars().take(256).collect();
        if !name.is_empty() {
            item.insert("name".to_string(), Value::String(name));
        }
        if payload.len() >= 12 {
            if let Some(attrs) = read_u16(payload, 10) {
                item.insert("file_attributes".to_string(), Value::from(u32::from(attrs)));
            }
            if let Some(size) = read_u32(payload, 2) {
                item.insert("file_size".to_string(), Value::from(size));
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
        SIG_PROPERTY_STORE => (
            "PropertyStoreDataBlock",
            json!({
                "property_store_size": payload.len() as u64,
                "sha256": sha256_hex(payload),
                "hex_preview": hex_lower(&payload[..payload.len().min(32)]),
                "decoded": false,
            }),
        ),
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
            "property_store": "serialized property store payloads are hashed, not decoded",
            "id_list": "ID list items expose bounded type/name summaries and payload digests",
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
