//! Outlook `.msg` parser built on the bounded CFB container reader.

use crate::diff::cfb::{Cfb, CfbEntry, CfbEntryKind, filetime_to_iso};
use encoding_rs::WINDOWS_1252;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

const MAX_MSG_STREAM_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MSG_NUMERIC_BYTES: u64 = 64;
const MAX_MSG_PREVIEW_CHARS: usize = 2048;

const PROP_SUBJECT: u16 = 0x0037;
const PROP_CLIENT_SUBMIT_TIME: u16 = 0x0039;
const PROP_CONVERSATION_TOPIC: u16 = 0x0070;
const PROP_TRANSPORT_HEADERS: u16 = 0x007D;
const PROP_MESSAGE_CLASS: u16 = 0x001A;
const PROP_SENDER_NAME: u16 = 0x0C1A;
const PROP_SENDER_EMAIL: u16 = 0x0C1F;
const PROP_DISPLAY_BCC: u16 = 0x0E02;
const PROP_DISPLAY_CC: u16 = 0x0E03;
const PROP_DISPLAY_TO: u16 = 0x0E04;
const PROP_DELIVERY_TIME: u16 = 0x0E06;
const PROP_BODY: u16 = 0x1000;
const PROP_HTML_BODY: u16 = 0x1013;
const PROP_INTERNET_MESSAGE_ID: u16 = 0x1035;
const PROP_CREATION_TIME: u16 = 0x3007;
const PROP_LAST_MODIFICATION_TIME: u16 = 0x3008;
const PROP_DISPLAY_NAME: u16 = 0x3001;

const PROP_RECIPIENT_DISPLAY_NAME: u16 = 0x5D01;
const PROP_RECIPIENT_EMAIL: u16 = 0x5D02;
const PROP_RECIPIENT_TYPE: u16 = 0x0C15;
const PROP_SMTP_ADDRESS: u16 = 0x39FE;

const PROP_ATTACH_LONG_FILENAME: u16 = 0x3704;
const PROP_ATTACH_SHORT_FILENAME: u16 = 0x3707;
const PROP_ATTACH_METHOD: u16 = 0x3701;
const PROP_ATTACH_DATA: u16 = 0x3705;

const RECIPIENT_STORAGE_PREFIX: &str = "__recip_version1.0_";
const ATTACHMENT_STORAGE_PREFIX: &str = "__attach_version1.0_";

struct PropertyStream<'a> {
    entry: &'a CfbEntry,
    prop_id: u16,
    prop_type: Option<u16>,
}

struct LoadedText {
    preview: String,
    text_chars: usize,
    preview_truncated: bool,
    raw_size: usize,
    raw_sha256: String,
}

/// Parse an Outlook `.msg` OLE container into structured message metadata,
/// recipients and attachments.
pub fn parse_msg(bytes: &[u8]) -> Result<Value, String> {
    let cfb = Cfb::parse(bytes).map_err(|error| format!("msg: {error}"))?;
    let has_property_streams = cfb.streams().any(|entry| {
        entry.name.eq_ignore_ascii_case("__properties_version1.0")
            || parse_property_stream_name(&entry.name).is_some()
    });
    let has_substorages = cfb.storages().any(|storage| {
        is_direct_root_child(&storage.path)
            && (has_prefix_ignore_ascii_case(&storage.name, RECIPIENT_STORAGE_PREFIX)
                || has_prefix_ignore_ascii_case(&storage.name, ATTACHMENT_STORAGE_PREFIX))
    });
    if !has_property_streams && !has_substorages {
        return Err("msg: missing Outlook message property streams".to_string());
    }

    let root_props = collect_property_streams(&cfb, "Root Entry");
    let mut message = Map::new();

    insert_optional_text(
        &mut message,
        "message_class",
        read_text_property(&cfb, &root_props, PROP_MESSAGE_CLASS)?,
    );
    insert_optional_text(
        &mut message,
        "subject",
        read_text_property(&cfb, &root_props, PROP_SUBJECT)?,
    );
    insert_optional_text(
        &mut message,
        "sender_name",
        read_text_property(&cfb, &root_props, PROP_SENDER_NAME)?,
    );
    insert_optional_text(
        &mut message,
        "sender_email",
        read_text_property(&cfb, &root_props, PROP_SENDER_EMAIL)?,
    );
    insert_optional_text(
        &mut message,
        "conversation_topic",
        read_text_property(&cfb, &root_props, PROP_CONVERSATION_TOPIC)?,
    );
    insert_optional_text(
        &mut message,
        "internet_message_id",
        read_text_property(&cfb, &root_props, PROP_INTERNET_MESSAGE_ID)?,
    );
    insert_optional_text(
        &mut message,
        "transport_headers",
        read_text_property(&cfb, &root_props, PROP_TRANSPORT_HEADERS)?,
    );
    insert_optional_text(
        &mut message,
        "display_to",
        read_text_property(&cfb, &root_props, PROP_DISPLAY_TO)?,
    );
    insert_optional_text(
        &mut message,
        "display_cc",
        read_text_property(&cfb, &root_props, PROP_DISPLAY_CC)?,
    );
    insert_optional_text(
        &mut message,
        "display_bcc",
        read_text_property(&cfb, &root_props, PROP_DISPLAY_BCC)?,
    );

    for (key, prop_id) in [
        ("client_submit_time", PROP_CLIENT_SUBMIT_TIME),
        ("delivery_time", PROP_DELIVERY_TIME),
        ("creation_time", PROP_CREATION_TIME),
        ("last_modification_time", PROP_LAST_MODIFICATION_TIME),
    ] {
        if let Some(time) = read_time_property(&cfb, &root_props, prop_id)? {
            message.insert(key.to_string(), Value::String(time));
        }
    }

    if let Some(body) = read_text_loaded(&cfb, &root_props, PROP_BODY)? {
        message.insert("body".to_string(), Value::String(body.preview));
        message.insert("body_chars".to_string(), Value::from(body.text_chars));
        message.insert("body_size".to_string(), Value::from(body.raw_size));
        message.insert("body_sha256".to_string(), Value::String(body.raw_sha256));
        message.insert(
            "body_truncated".to_string(),
            Value::Bool(body.preview_truncated),
        );
    }
    if let Some(html) = read_text_loaded(&cfb, &root_props, PROP_HTML_BODY)? {
        message.insert("html".to_string(), Value::String(html.preview));
        message.insert("html_chars".to_string(), Value::from(html.text_chars));
        message.insert("html_size".to_string(), Value::from(html.raw_size));
        message.insert("html_sha256".to_string(), Value::String(html.raw_sha256));
        message.insert(
            "html_truncated".to_string(),
            Value::Bool(html.preview_truncated),
        );
    }

    let recipients = parse_recipients(&cfb)?;
    let attachments = parse_attachments(&cfb)?;

    Ok(serde_json::json!({
        "format": "msg",
        "message": Value::Object(message),
        "recipients": recipients,
        "attachments": attachments,
    }))
}

fn parse_recipients(cfb: &Cfb<'_>) -> Result<Vec<Value>, String> {
    let mut storages = collect_storages(cfb, RECIPIENT_STORAGE_PREFIX);
    storages.sort_by(|left, right| {
        storage_order_key(left.name.as_str(), RECIPIENT_STORAGE_PREFIX)
            .cmp(&storage_order_key(
                right.name.as_str(),
                RECIPIENT_STORAGE_PREFIX,
            ))
            .then_with(|| left.path.cmp(&right.path))
    });
    let mut recipients = Vec::with_capacity(storages.len().min(256));
    for (index, storage) in storages.into_iter().enumerate() {
        let props = collect_property_streams(cfb, &storage.path);
        let mut recipient = Map::new();
        recipient.insert("index".to_string(), Value::from(index as u64));
        if let Some(name) = read_text_property(cfb, &props, PROP_RECIPIENT_DISPLAY_NAME)? {
            recipient.insert("display_name".to_string(), Value::String(name));
        } else if let Some(name) = read_text_property(cfb, &props, PROP_DISPLAY_NAME)? {
            recipient.insert("display_name".to_string(), Value::String(name));
        }
        if let Some(email) = read_text_property(cfb, &props, PROP_RECIPIENT_EMAIL)? {
            recipient.insert("email".to_string(), Value::String(email));
        } else if let Some(email) = read_text_property(cfb, &props, PROP_SMTP_ADDRESS)? {
            recipient.insert("email".to_string(), Value::String(email));
        }
        if let Some(raw_type) = read_integer_property(cfb, &props, PROP_RECIPIENT_TYPE)? {
            recipient.insert("recipient_type_raw".to_string(), Value::from(raw_type));
            recipient.insert(
                "recipient_type".to_string(),
                Value::String(recipient_type_label(raw_type).to_string()),
            );
        }
        recipients.push(Value::Object(recipient));
    }
    Ok(recipients)
}

fn parse_attachments(cfb: &Cfb<'_>) -> Result<Vec<Value>, String> {
    let mut storages = collect_storages(cfb, ATTACHMENT_STORAGE_PREFIX);
    storages.sort_by(|left, right| {
        storage_order_key(left.name.as_str(), ATTACHMENT_STORAGE_PREFIX)
            .cmp(&storage_order_key(
                right.name.as_str(),
                ATTACHMENT_STORAGE_PREFIX,
            ))
            .then_with(|| left.path.cmp(&right.path))
    });
    let mut attachments = Vec::with_capacity(storages.len().min(256));
    for (index, storage) in storages.into_iter().enumerate() {
        let props = collect_property_streams(cfb, &storage.path);
        let mut attachment = Map::new();
        attachment.insert("index".to_string(), Value::from(index as u64));
        let long_name = read_text_property(cfb, &props, PROP_ATTACH_LONG_FILENAME)?;
        let short_name = read_text_property(cfb, &props, PROP_ATTACH_SHORT_FILENAME)?;
        let display_name = if long_name.is_none() && short_name.is_none() {
            read_text_property(cfb, &props, PROP_DISPLAY_NAME)?
        } else {
            None
        };
        if let Some(name) = long_name {
            attachment.insert("long_filename".to_string(), Value::String(name.clone()));
            attachment.insert("filename".to_string(), Value::String(name));
        }
        if let Some(name) = short_name {
            attachment.insert("short_filename".to_string(), Value::String(name.clone()));
            if !attachment.contains_key("filename") {
                attachment.insert("filename".to_string(), Value::String(name));
            }
        }
        if let Some(name) = display_name
            && !attachment.contains_key("filename")
        {
            attachment.insert("filename".to_string(), Value::String(name));
        }
        if let Some(method) = read_integer_property(cfb, &props, PROP_ATTACH_METHOD)? {
            attachment.insert("attach_method".to_string(), Value::from(method));
            attachment.insert(
                "attach_method_name".to_string(),
                Value::String(attachment_method_label(method).to_string()),
            );
        }
        if let Some(data_prop) = pick_property(
            &props,
            PROP_ATTACH_DATA,
            &[0x0102, 0x000D, 0x001F, 0x001E],
            true,
        )? {
            let data = cfb
                .read_stream_bounded(&data_prop.entry.path, MAX_MSG_STREAM_BYTES)
                .map_err(|error| format!("msg: attachment data: {error}"))?;
            attachment.insert("data_size".to_string(), Value::from(data.len() as u64));
            attachment.insert("data_sha256".to_string(), Value::String(hex_digest(&data)));
        }
        attachments.push(Value::Object(attachment));
    }
    Ok(attachments)
}

fn collect_storages<'a>(cfb: &'a Cfb<'_>, prefix: &str) -> Vec<&'a CfbEntry> {
    cfb.entries()
        .iter()
        .filter(|entry| {
            entry.kind == CfbEntryKind::Storage
                && is_direct_root_child(&entry.path)
                && has_prefix_ignore_ascii_case(&entry.name, prefix)
        })
        .collect()
}

fn collect_property_streams<'a>(cfb: &'a Cfb<'_>, storage_path: &str) -> Vec<PropertyStream<'a>> {
    let mut streams = Vec::new();
    for entry in cfb.streams() {
        if parent_path(&entry.path) != Some(storage_path) {
            continue;
        }
        let Some((prop_id, prop_type)) = parse_property_stream_name(&entry.name) else {
            continue;
        };
        streams.push(PropertyStream {
            entry,
            prop_id,
            prop_type,
        });
    }
    streams.sort_by(|left, right| {
        left.prop_id
            .cmp(&right.prop_id)
            .then_with(|| left.prop_type.cmp(&right.prop_type))
            .then_with(|| left.entry.name.cmp(&right.entry.name))
    });
    streams
}

fn parse_property_stream_name(name: &str) -> Option<(u16, Option<u16>)> {
    const PREFIX: &str = "__substg1.0_";
    if name.len() < PREFIX.len()
        || !name
            .get(..PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PREFIX))
    {
        return None;
    }
    let suffix = name.get(PREFIX.len()..)?;
    if suffix.len() != 4 && suffix.len() != 8 {
        return None;
    }
    if !suffix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let prop_id = u16::from_str_radix(suffix.get(..4)?, 16).ok()?;
    let prop_type = if suffix.len() == 8 {
        Some(u16::from_str_radix(suffix.get(4..8)?, 16).ok()?)
    } else {
        None
    };
    Some((prop_id, prop_type))
}

fn parent_path(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

fn is_direct_root_child(path: &str) -> bool {
    path.strip_prefix("Root Entry/")
        .is_some_and(|rest| !rest.contains('/'))
}

fn has_prefix_ignore_ascii_case(name: &str, prefix: &str) -> bool {
    name.len() >= prefix.len()
        && name
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

fn storage_order_key(name: &str, prefix: &str) -> (u32, String) {
    let lowered = name.to_ascii_lowercase();
    let lowered_prefix = prefix.to_ascii_lowercase();
    let suffix = lowered
        .strip_prefix(&lowered_prefix)
        .unwrap_or(lowered.as_str())
        .trim_start_matches('#');
    let index = u32::from_str_radix(suffix, 16)
        .or_else(|_| suffix.parse::<u32>())
        .unwrap_or(u32::MAX);
    (index, lowered)
}

fn candidate_rank(prop: &PropertyStream<'_>, preferred: &[u16]) -> (usize, u16) {
    match prop.prop_type {
        Some(prop_type) => preferred
            .iter()
            .position(|preferred_type| *preferred_type == prop_type)
            .map(|index| (index, prop_type))
            .unwrap_or((preferred.len() + 1, prop_type)),
        None => (preferred.len(), 0),
    }
}

fn pick_property<'a>(
    props: &'a [PropertyStream<'a>],
    prop_id: u16,
    preferred: &[u16],
    allow_untyped: bool,
) -> Result<Option<&'a PropertyStream<'a>>, String> {
    let mut candidates: Vec<&PropertyStream<'a>> = props
        .iter()
        .filter(|prop| {
            prop.prop_id == prop_id
                && (allow_untyped || prop.prop_type.is_some())
                && prop
                    .prop_type
                    .is_none_or(|kind| preferred.contains(&kind) || kind == 0)
        })
        .collect();
    candidates.sort_by(|left, right| {
        candidate_rank(left, preferred)
            .cmp(&candidate_rank(right, preferred))
            .then_with(|| left.entry.name.cmp(&right.entry.name))
    });
    Ok(candidates.into_iter().next())
}

fn pick_text_property<'a>(
    props: &'a [PropertyStream<'a>],
    prop_id: u16,
) -> Result<Option<&'a PropertyStream<'a>>, String> {
    pick_property(props, prop_id, &[0x001F, 0x001E], true)
}

fn read_text_property(
    cfb: &Cfb<'_>,
    props: &[PropertyStream<'_>],
    prop_id: u16,
) -> Result<Option<String>, String> {
    let Some(prop) = pick_text_property(props, prop_id)? else {
        return Ok(None);
    };
    let bytes = cfb
        .read_stream_bounded(&prop.entry.path, MAX_MSG_STREAM_BYTES)
        .map_err(|error| format!("msg: property {:04X}: {error}", prop.prop_id))?;
    Ok(Some(decode_property_text(&bytes, prop.prop_type)))
}

fn read_text_loaded(
    cfb: &Cfb<'_>,
    props: &[PropertyStream<'_>],
    prop_id: u16,
) -> Result<Option<LoadedText>, String> {
    let Some(prop) = pick_text_property(props, prop_id)? else {
        return Ok(None);
    };
    let bytes = cfb
        .read_stream_bounded(&prop.entry.path, MAX_MSG_STREAM_BYTES)
        .map_err(|error| format!("msg: property {:04X}: {error}", prop.prop_id))?;
    let text = decode_property_text(&bytes, prop.prop_type);
    let text_chars = text.chars().count();
    let (preview, preview_truncated) = preview_chars(&text, MAX_MSG_PREVIEW_CHARS);
    Ok(Some(LoadedText {
        preview,
        text_chars,
        preview_truncated,
        raw_size: bytes.len(),
        raw_sha256: hex_digest(&bytes),
    }))
}

fn read_integer_property(
    cfb: &Cfb<'_>,
    props: &[PropertyStream<'_>],
    prop_id: u16,
) -> Result<Option<i64>, String> {
    let Some(prop) = pick_property(props, prop_id, &[0x0003, 0x0002, 0x000B, 0x0014], true)? else {
        return Ok(None);
    };
    let bytes = cfb
        .read_stream_bounded(&prop.entry.path, MAX_MSG_NUMERIC_BYTES)
        .map_err(|error| format!("msg: property {:04X}: {error}", prop.prop_id))?;
    let value = match bytes.len() {
        0 => 0,
        1 => i64::from(bytes[0]),
        2 => i64::from(i16::from_le_bytes([bytes[0], bytes[1]])),
        _ => {
            let raw = [
                *bytes.first().unwrap_or(&0),
                *bytes.get(1).unwrap_or(&0),
                *bytes.get(2).unwrap_or(&0),
                *bytes.get(3).unwrap_or(&0),
            ];
            i64::from(i32::from_le_bytes(raw))
        }
    };
    Ok(Some(value))
}

fn read_time_property(
    cfb: &Cfb<'_>,
    props: &[PropertyStream<'_>],
    prop_id: u16,
) -> Result<Option<String>, String> {
    let Some(prop) = pick_property(props, prop_id, &[0x0040], true)? else {
        return Ok(None);
    };
    let bytes = cfb
        .read_stream_bounded(&prop.entry.path, MAX_MSG_NUMERIC_BYTES)
        .map_err(|error| format!("msg: property {:04X}: {error}", prop.prop_id))?;
    if bytes.len() < 8 {
        return Ok(None);
    }
    let raw: [u8; 8] = bytes
        .get(..8)
        .and_then(|slice| slice.try_into().ok())
        .unwrap_or([0; 8]);
    Ok(filetime_to_iso(u64::from_le_bytes(raw)))
}

fn decode_property_text(bytes: &[u8], prop_type: Option<u16>) -> String {
    match prop_type {
        Some(0x001F) => decode_utf16le(bytes),
        Some(0x001E) => decode_utf8_or_cp1252(bytes),
        _ => {
            if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
                decode_utf16le(rest)
            } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
                decode_utf16be(rest)
            } else if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                strip_trailing_nul(String::from_utf8_lossy(rest).into_owned())
            } else if looks_like_utf16le(bytes) {
                decode_utf16le(bytes)
            } else {
                decode_utf8_or_cp1252(bytes)
            }
        }
    }
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    strip_trailing_nul(String::from_utf16_lossy(&units))
}

fn decode_utf16be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_be_bytes(*chunk))
        .collect();
    strip_trailing_nul(String::from_utf16_lossy(&units))
}

fn decode_utf8_or_cp1252(bytes: &[u8]) -> String {
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == 0 {
        end -= 1;
    }
    let trimmed = bytes.get(..end).unwrap_or_default();
    match std::str::from_utf8(trimmed) {
        Ok(text) => text.to_string(),
        Err(_) => WINDOWS_1252.decode(trimmed).0.into_owned(),
    }
}

fn strip_trailing_nul(mut text: String) -> String {
    while text.ends_with('\0') {
        text.pop();
    }
    text
}

fn looks_like_utf16le(bytes: &[u8]) -> bool {
    if bytes.len() < 2 || !bytes.len().is_multiple_of(2) {
        return false;
    }
    let chunks = bytes.as_chunks::<2>().0;
    let odd_nuls = chunks.iter().filter(|chunk| chunk[1] == 0).count();
    let even_nuls = chunks.iter().filter(|chunk| chunk[0] == 0).count();
    odd_nuls > even_nuls && odd_nuls * 2 >= chunks.len()
}

fn preview_chars(text: &str, limit: usize) -> (String, bool) {
    let mut chars = text.chars();
    let preview: String = chars.by_ref().take(limit).collect();
    (preview, chars.next().is_some())
}

fn recipient_type_label(value: i64) -> &'static str {
    match value {
        1 => "to",
        2 => "cc",
        3 => "bcc",
        _ => "unknown",
    }
}

fn attachment_method_label(value: i64) -> &'static str {
    match value {
        1 => "by_value",
        2 => "by_reference",
        3 => "by_reference_resolve",
        4 => "by_reference_only",
        5 => "embedded_message",
        6 => "ole_object",
        _ => "unknown",
    }
}

fn insert_optional_text(map: &mut Map<String, Value>, key: &str, value: Option<String>) {
    if let Some(text) = value {
        map.insert(key.to_string(), Value::String(text));
    }
}

fn hex_digest(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
#[path = "../../tests/unit/diff/msg.rs"]
mod tests;
