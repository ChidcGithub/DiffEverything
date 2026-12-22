//! PowerPoint 97-2003 binary `.ppt` extractor built on the bounded CFB reader.

use crate::diff::cfb::{Cfb, CfbEntryKind};
use crate::diff::legacy_doc::parse_summary_information;
use encoding_rs::WINDOWS_1252;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

const MAX_PPT_STREAM_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PPT_CURRENT_USER_BYTES: u64 = 64 * 1024;
const MAX_PPT_SUMMARY_BYTES: u64 = 1024 * 1024;
const MAX_PPT_RECORDS: usize = 200_000;
const MAX_PPT_DEPTH: usize = 64;
const MAX_PPT_SLIDES: usize = 4096;
const MAX_PPT_TEXT_CHARS: usize = 1_000_000;
const MAX_PPT_REPORTED_ATOMS: usize = 512;
const MAX_PPT_ATOM_PREVIEW_CHARS: usize = 1024;

const REC_DOCUMENT: u16 = 1000;
const REC_SLIDE: u16 = 1006;
const REC_SLIDE_PERSIST_ATOM: u16 = 1011;
const REC_TEXT_HEADER_ATOM: u16 = 3999;
const REC_TEXT_CHARS_ATOM: u16 = 4000;
const REC_TEXT_BYTES_ATOM: u16 = 4008;
const REC_CSTRING: u16 = 4026;
const REC_SLIDE_LIST_WITH_TEXT: u16 = 4080;
const REC_USER_EDIT_ATOM: u16 = 4085;
const REC_CURRENT_USER_ATOM: u16 = 0x0FF6;

#[derive(Default)]
struct SlideInfo {
    persist_id_ref: Option<u32>,
    flags: Option<u32>,
    number_texts: Option<u32>,
    slide_id: Option<u32>,
    reserved: Option<u32>,
    text: String,
    text_chars: usize,
    text_atoms: usize,
}

#[derive(Default)]
struct PptState {
    slides: Vec<SlideInfo>,
    current_slide: Option<usize>,
    text: String,
    text_chars: usize,
    text_atoms: usize,
    text_atoms_reported: Vec<Value>,
    text_truncated: bool,
    atoms_truncated: bool,
    record_count: usize,
    container_count: usize,
    record_types: BTreeMap<String, usize>,
    records_truncated: bool,
    depth_truncated: bool,
    slides_truncated: bool,
    malformed: bool,
}

/// Parse a PowerPoint 97-2003 `.ppt` presentation. Record traversal is bounded
/// and malformed tails are reported in the summary rather than panicking.
pub fn parse_legacy_ppt(bytes: &[u8]) -> Result<Value, String> {
    let cfb = Cfb::parse(bytes).map_err(|error| format!("ppt: {error}"))?;
    let document_entry = cfb
        .find_entry("PowerPoint Document")
        .filter(|entry| entry.kind == CfbEntryKind::Stream)
        .ok_or_else(|| "ppt: missing PowerPoint Document stream".to_string())?;
    let document = cfb
        .read_stream_bounded(&document_entry.path, MAX_PPT_STREAM_BYTES)
        .map_err(|error| format!("ppt: PowerPoint Document: {error}"))?;

    let mut state = PptState::default();
    parse_record_range(&document, 0, document.len(), 0, &mut state);

    let current_user = match cfb.find_entry("Current User") {
        Some(entry) if entry.kind == CfbEntryKind::Stream => cfb
            .read_stream_bounded(&entry.path, MAX_PPT_CURRENT_USER_BYTES)
            .ok()
            .and_then(|bytes| parse_current_user(&bytes)),
        _ => None,
    };

    let metadata = cfb
        .find_entry("SummaryInformation")
        .filter(|entry| entry.kind == CfbEntryKind::Stream)
        .and_then(|entry| {
            cfb.read_stream_bounded(&entry.path, MAX_PPT_SUMMARY_BYTES)
                .ok()
        })
        .and_then(|bytes| parse_summary_information(&bytes).ok());

    let slides: Vec<Value> = state
        .slides
        .iter()
        .enumerate()
        .map(|(index, slide)| {
            let mut object = Map::new();
            object.insert("index".to_string(), Value::from(index as u64));
            if let Some(value) = slide.persist_id_ref {
                object.insert("persist_id_ref".to_string(), Value::from(value));
            }
            if let Some(value) = slide.flags {
                object.insert("flags".to_string(), Value::from(value));
            }
            if let Some(value) = slide.number_texts {
                object.insert("number_texts".to_string(), Value::from(value));
            }
            if let Some(value) = slide.slide_id {
                object.insert("slide_id".to_string(), Value::from(value));
            }
            if let Some(value) = slide.reserved {
                object.insert("reserved".to_string(), Value::from(value));
            }
            object.insert(
                "text_atoms".to_string(),
                Value::from(slide.text_atoms as u64),
            );
            object.insert("text".to_string(), Value::String(slide.text.clone()));
            Value::Object(object)
        })
        .collect();

    let record_types: Map<String, Value> = state
        .record_types
        .iter()
        .map(|(key, count)| (key.clone(), Value::from(*count as u64)))
        .collect();

    let mut result = Map::new();
    result.insert("format".to_string(), Value::String("ppt".to_string()));
    result.insert(
        "current_user".to_string(),
        current_user.unwrap_or(Value::Null),
    );
    if let Some(metadata) = metadata {
        result.insert("metadata".to_string(), metadata);
    }
    result.insert(
        "record_count".to_string(),
        Value::from(state.record_count as u64),
    );
    result.insert(
        "container_count".to_string(),
        Value::from(state.container_count as u64),
    );
    result.insert("record_types".to_string(), Value::Object(record_types));
    result.insert(
        "slide_count".to_string(),
        Value::from(state.slides.len() as u64),
    );
    result.insert("slides".to_string(), Value::Array(slides));
    result.insert("text".to_string(), Value::String(state.text));
    result.insert(
        "text_chars".to_string(),
        Value::from(state.text_chars as u64),
    );
    result.insert(
        "text_atom_count".to_string(),
        Value::from(state.text_atoms as u64),
    );
    result.insert(
        "text_atoms".to_string(),
        Value::Array(state.text_atoms_reported),
    );
    result.insert(
        "text_atoms_truncated".to_string(),
        Value::Bool(state.atoms_truncated),
    );
    result.insert(
        "text_truncated".to_string(),
        Value::Bool(state.text_truncated),
    );
    result.insert(
        "records_truncated".to_string(),
        Value::Bool(state.records_truncated),
    );
    result.insert(
        "depth_truncated".to_string(),
        Value::Bool(state.depth_truncated),
    );
    result.insert(
        "slides_truncated".to_string(),
        Value::Bool(state.slides_truncated),
    );
    result.insert("malformed".to_string(), Value::Bool(state.malformed));
    let truncated = state.text_truncated
        || state.atoms_truncated
        || state.records_truncated
        || state.depth_truncated
        || state.slides_truncated
        || state.malformed;
    result.insert("truncated".to_string(), Value::Bool(truncated));
    Ok(Value::Object(result))
}

fn parse_record_range(data: &[u8], start: usize, end: usize, depth: usize, state: &mut PptState) {
    let mut pos = start;
    while pos < end {
        if state.record_count >= MAX_PPT_RECORDS {
            state.records_truncated = true;
            break;
        }
        let header_end = match pos.checked_add(8) {
            Some(value) if value <= end => value,
            _ => {
                state.malformed = true;
                break;
            }
        };
        let Some(header) = data.get(pos..header_end) else {
            state.malformed = true;
            break;
        };
        let ver_instance = u16::from_le_bytes([header[0], header[1]]);
        let rec_ver = ver_instance & 0x000F;
        let rec_type = u16::from_le_bytes([header[2], header[3]]);
        let rec_len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let payload_start = header_end;
        let payload_end = match usize::try_from(rec_len)
            .ok()
            .and_then(|length| payload_start.checked_add(length))
        {
            Some(value) if value <= end => value,
            _ => {
                state.malformed = true;
                break;
            }
        };
        state.record_count += 1;
        *state
            .record_types
            .entry(record_type_label(rec_type).to_string())
            .or_insert(0) += 1;

        let payload = data.get(payload_start..payload_end).unwrap_or(&[]);
        if rec_type == REC_SLIDE_PERSIST_ATOM {
            if state.slides.len() >= MAX_PPT_SLIDES {
                state.slides_truncated = true;
                state.current_slide = None;
            } else {
                let slide = parse_slide_persist(payload);
                state.slides.push(slide);
                state.current_slide = Some(state.slides.len() - 1);
            }
        } else if rec_ver == 0x0F {
            state.container_count += 1;
            if payload_end > payload_start {
                if depth >= MAX_PPT_DEPTH {
                    state.depth_truncated = true;
                } else {
                    parse_record_range(data, payload_start, payload_end, depth + 1, state);
                }
            }
        } else {
            match rec_type {
                REC_TEXT_CHARS_ATOM => {
                    let text = decode_utf16le(payload);
                    append_text(state, "TextCharsAtom", &text);
                }
                REC_TEXT_BYTES_ATOM => {
                    let text = decode_bytes(payload);
                    append_text(state, "TextBytesAtom", &text);
                }
                _ => {}
            }
        }
        pos = payload_end;
    }
}

fn parse_slide_persist(payload: &[u8]) -> SlideInfo {
    let read = |offset: usize| -> Option<u32> {
        let end = offset.checked_add(4)?;
        let raw: [u8; 4] = payload.get(offset..end)?.try_into().ok()?;
        Some(u32::from_le_bytes(raw))
    };
    SlideInfo {
        persist_id_ref: read(0),
        flags: read(4),
        number_texts: read(8),
        slide_id: read(12),
        reserved: read(16),
        text: String::new(),
        text_chars: 0,
        text_atoms: 0,
    }
}

fn append_text(state: &mut PptState, atom_type: &str, text: &str) {
    let chars = text.chars().count();
    state.text_atoms += 1;
    if state.text_atoms_reported.len() < MAX_PPT_REPORTED_ATOMS {
        let preview: String = text.chars().take(MAX_PPT_ATOM_PREVIEW_CHARS).collect();
        let preview_truncated = text.chars().count() > MAX_PPT_ATOM_PREVIEW_CHARS;
        let mut atom = Map::new();
        atom.insert("type".to_string(), Value::String(atom_type.to_string()));
        if let Some(slide_index) = state.current_slide {
            atom.insert("slide".to_string(), Value::from(slide_index as u64));
        }
        atom.insert("chars".to_string(), Value::from(chars as u64));
        atom.insert("preview".to_string(), Value::String(preview));
        atom.insert(
            "preview_truncated".to_string(),
            Value::Bool(preview_truncated),
        );
        state.text_atoms_reported.push(Value::Object(atom));
    } else {
        state.atoms_truncated = true;
    }

    let separator = usize::from(!state.text.is_empty());
    let remaining = MAX_PPT_TEXT_CHARS
        .saturating_sub(state.text_chars)
        .saturating_sub(separator);
    let accepted = if chars <= remaining {
        text.to_string()
    } else {
        state.text_truncated = true;
        text.chars().take(remaining).collect()
    };
    let accepted_chars = accepted.chars().count();
    if accepted_chars > 0 {
        if !state.text.is_empty() {
            state.text.push('\n');
            state.text_chars += 1;
        }
        state.text.push_str(&accepted);
        state.text_chars += accepted_chars;
    }

    if let Some(slide_index) = state.current_slide
        && let Some(slide) = state.slides.get_mut(slide_index)
    {
        slide.text_atoms += 1;
        if accepted_chars > 0 {
            let separator = usize::from(!slide.text.is_empty());
            let slide_remaining = MAX_PPT_TEXT_CHARS
                .saturating_sub(slide.text_chars)
                .saturating_sub(separator);
            if slide_remaining > 0 {
                if !slide.text.is_empty() {
                    slide.text.push('\n');
                    slide.text_chars += 1;
                }
                if accepted_chars <= slide_remaining {
                    slide.text.push_str(&accepted);
                    slide.text_chars += accepted_chars;
                } else {
                    let take: String = accepted.chars().take(slide_remaining).collect();
                    let take_chars = take.chars().count();
                    slide.text.push_str(&take);
                    slide.text_chars += take_chars;
                    state.text_truncated = true;
                }
            } else {
                state.text_truncated = true;
            }
        }
    }
}

fn parse_current_user(bytes: &[u8]) -> Option<Value> {
    let mut payload = bytes;
    if bytes.len() >= 8 {
        let rec_type = u16::from_le_bytes([bytes[2], bytes[3]]);
        let rec_len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        if rec_type == REC_CURRENT_USER_ATOM
            && let Some(end) = 8usize.checked_add(rec_len)
            && let Some(record) = bytes.get(8..end)
        {
            payload = record;
        }
    }
    if payload.len() < 22 {
        return None;
    }
    let size = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let header_token = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let offset_to_current_edit =
        u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
    let user_name_len = u16::from_le_bytes([payload[12], payload[13]]) as usize;
    let doc_file_version = u32::from_le_bytes([payload[14], payload[15], payload[16], payload[17]]);
    let minor_version = payload[18];
    let major_version = payload[19];
    let reserved = u16::from_le_bytes([payload[20], payload[21]]);
    let name_end = 22usize.checked_add(user_name_len)?;
    let name_bytes = payload.get(22..name_end)?;
    let user_name = if user_name_len.is_multiple_of(2) {
        decode_utf16le(name_bytes)
    } else {
        decode_bytes(name_bytes)
    };
    let mut current = Map::new();
    current.insert("size".to_string(), Value::from(size));
    current.insert("header_token".to_string(), Value::from(header_token));
    current.insert(
        "header_token_hex".to_string(),
        Value::String(format!("0x{header_token:08X}")),
    );
    current.insert(
        "offset_to_current_edit".to_string(),
        Value::from(offset_to_current_edit),
    );
    current.insert("user_name".to_string(), Value::String(user_name));
    current.insert(
        "doc_file_version".to_string(),
        Value::from(doc_file_version),
    );
    current.insert(
        "minor_version".to_string(),
        Value::from(u16::from(minor_version)),
    );
    current.insert(
        "major_version".to_string(),
        Value::from(u16::from(major_version)),
    );
    current.insert("reserved".to_string(), Value::from(reserved));
    Some(Value::Object(current))
}

fn record_type_label(rec_type: u16) -> String {
    match rec_type {
        REC_DOCUMENT => "Document".to_string(),
        REC_SLIDE => "Slide".to_string(),
        REC_SLIDE_PERSIST_ATOM => "SlidePersistAtom".to_string(),
        REC_TEXT_HEADER_ATOM => "TextHeaderAtom".to_string(),
        REC_TEXT_CHARS_ATOM => "TextCharsAtom".to_string(),
        REC_TEXT_BYTES_ATOM => "TextBytesAtom".to_string(),
        REC_CSTRING => "CString".to_string(),
        REC_SLIDE_LIST_WITH_TEXT => "SlideListWithText".to_string(),
        REC_USER_EDIT_ATOM => "UserEditAtom".to_string(),
        REC_CURRENT_USER_ATOM => "CurrentUserAtom".to_string(),
        other => format!("Record:{other}"),
    }
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    let mut text = String::from_utf16_lossy(&units);
    while text.ends_with('\0') {
        text.pop();
    }
    text
}

fn decode_bytes(bytes: &[u8]) -> String {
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

#[cfg(test)]
#[path = "../../tests/unit/diff/legacy_ppt.rs"]
mod tests;
