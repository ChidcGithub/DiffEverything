//! Word 97-2003 binary `.doc` extractor built on the bounded CFB reader.

use crate::diff::cfb::{Cfb, filetime_to_iso};
use encoding_rs::WINDOWS_1252;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MAX_DOC_WORD_STREAM_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DOC_TABLE_STREAM_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DOC_SUMMARY_STREAM_BYTES: u64 = 1024 * 1024;
const MAX_DOC_PIECES: usize = 65_536;
const MAX_DOC_REPORTED_PIECES: usize = 512;
const MAX_DOC_TEXT_CHARS: usize = 1_000_000;
const MAX_SUMMARY_PROPERTIES: usize = 1024;

const FIB_IDENT: u16 = 0xA5EC;
const FIB_CLX_PAIR_INDEX: usize = 33;
const FIB_FC_LCB_OFFSET: usize = 0x9A;

struct Piece {
    cp_start: u32,
    cp_end: u32,
    fc: u32,
    compressed: bool,
    text: String,
}

/// Parse a legacy Word 97-2003 `.doc` document. Malformed or encrypted
/// structures return an error so the engine can fall back to a binary diff.
pub fn parse_legacy_doc(bytes: &[u8]) -> Result<Value, String> {
    let cfb = Cfb::parse(bytes).map_err(|error| format!("doc: {error}"))?;
    let word_entry = cfb
        .find_entry("WordDocument")
        .filter(|entry| entry.kind == crate::diff::cfb::CfbEntryKind::Stream)
        .ok_or_else(|| "doc: missing WordDocument stream".to_string())?;
    let word = cfb
        .read_stream_bounded(&word_entry.path, MAX_DOC_WORD_STREAM_BYTES)
        .map_err(|error| format!("doc: WordDocument: {error}"))?;
    if word.len() < 0x1AA {
        return Err(format!(
            "doc: WordDocument stream is too short for a Word 97 FIB ({} bytes)",
            word.len()
        ));
    }
    let ident = read_u16_at(&word, 0x00).unwrap_or(0);
    if ident != FIB_IDENT {
        return Err(format!(
            "doc: invalid FIB identifier 0x{ident:04X} (expected 0x{FIB_IDENT:04X})"
        ));
    }
    let n_fib = read_u16_at(&word, 0x02).unwrap_or(0);
    let flags = read_u16_at(&word, 0x0A).unwrap_or(0);
    let f_complex = flags & 0x0004 != 0;
    let encrypted = flags & 0x0100 != 0;
    let use_1_table = flags & 0x0200 != 0;
    let table_stream_name = if use_1_table { "1Table" } else { "0Table" };
    let ccp_text = read_u32_at(&word, 0x4C).unwrap_or(0);
    let cb_rg_fc_lcb = read_u16_at(&word, 0x98).unwrap_or(0);
    let mut doc = Map::new();
    doc.insert("format".to_string(), Value::String("doc".to_string()));
    doc.insert("n_fib".to_string(), Value::from(n_fib));
    doc.insert("flags".to_string(), Value::from(flags));
    doc.insert("f_complex".to_string(), Value::Bool(f_complex));
    doc.insert("encrypted".to_string(), Value::Bool(encrypted));
    doc.insert(
        "table_stream".to_string(),
        Value::String(table_stream_name.to_string()),
    );
    doc.insert("ccp_text".to_string(), Value::from(ccp_text));

    if encrypted {
        if let Some(summary) = read_summary_information(&cfb) {
            doc.insert("metadata".to_string(), summary);
        }
        doc.insert("text".to_string(), Value::String(String::new()));
        doc.insert("text_chars".to_string(), Value::from(0u64));
        doc.insert("text_truncated".to_string(), Value::Bool(false));
        doc.insert(
            "word_document_sha256".to_string(),
            Value::String(hex_digest(&word)),
        );
        return Ok(Value::Object(doc));
    }

    if cb_rg_fc_lcb as usize <= FIB_CLX_PAIR_INDEX {
        return Err(format!(
            "doc: FIB declares {cb_rg_fc_lcb} FC/LCB pairs; Clx pair is missing"
        ));
    }
    let clx_offset = FIB_FC_LCB_OFFSET
        .checked_add(
            FIB_CLX_PAIR_INDEX
                .checked_mul(8)
                .ok_or_else(|| "doc: Clx pair offset overflow".to_string())?,
        )
        .ok_or_else(|| "doc: Clx pair offset overflow".to_string())?;
    let fc_clx = read_u32_at(&word, clx_offset)
        .ok_or_else(|| "doc: FIB is missing the Clx offset".to_string())?;
    let lcb_clx = read_u32_at(&word, clx_offset + 4)
        .ok_or_else(|| "doc: FIB is missing the Clx length".to_string())?;
    if lcb_clx == 0 {
        return Err("doc: FIB Clx length is zero".to_string());
    }

    let table_entry = cfb
        .find_entry(table_stream_name)
        .filter(|entry| entry.kind == crate::diff::cfb::CfbEntryKind::Stream)
        .ok_or_else(|| format!("doc: missing {table_stream_name} stream"))?;
    let table = cfb
        .read_stream_bounded(&table_entry.path, MAX_DOC_TABLE_STREAM_BYTES)
        .map_err(|error| format!("doc: {table_stream_name}: {error}"))?;

    let (pieces, piece_count) = parse_clx(&table, &word, fc_clx, lcb_clx)?;
    let mut text = String::new();
    let mut text_chars = 0usize;
    let mut text_truncated = false;
    let mut reported_pieces = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        if index < MAX_DOC_REPORTED_PIECES {
            reported_pieces.push(serde_json::json!({
                "cp_start": piece.cp_start,
                "cp_end": piece.cp_end,
                "fc": piece.fc,
                "compressed": piece.compressed,
                "chars": piece.text.chars().count(),
            }));
        }
        if !text_truncated {
            let remaining = MAX_DOC_TEXT_CHARS.saturating_sub(text_chars);
            if remaining == 0 {
                text_truncated = !piece.text.is_empty();
            } else {
                let piece_chars = piece.text.chars().count();
                if piece_chars <= remaining {
                    text.push_str(&piece.text);
                    text_chars += piece_chars;
                } else {
                    text.extend(piece.text.chars().take(remaining));
                    text_chars += remaining;
                    text_truncated = true;
                }
            }
        }
    }

    doc.insert("piece_count".to_string(), Value::from(piece_count as u64));
    doc.insert(
        "pieces_truncated".to_string(),
        Value::Bool(piece_count > MAX_DOC_REPORTED_PIECES),
    );
    doc.insert("pieces".to_string(), Value::Array(reported_pieces));
    doc.insert("text".to_string(), Value::String(text.clone()));
    doc.insert("text_chars".to_string(), Value::from(text_chars as u64));
    doc.insert("text_truncated".to_string(), Value::Bool(text_truncated));
    doc.insert(
        "text_sha256".to_string(),
        Value::String(hex_digest(text.as_bytes())),
    );
    if let Some(summary) = read_summary_information(&cfb) {
        doc.insert("metadata".to_string(), summary);
    }
    Ok(Value::Object(doc))
}

fn parse_clx(
    table: &[u8],
    word: &[u8],
    fc_clx: u32,
    lcb_clx: u32,
) -> Result<(Vec<Piece>, usize), String> {
    let start = usize::try_from(fc_clx)
        .map_err(|_| "doc: Clx offset exceeds addressable memory".to_string())?;
    let length = usize::try_from(lcb_clx)
        .map_err(|_| "doc: Clx length exceeds addressable memory".to_string())?;
    let end = start
        .checked_add(length)
        .ok_or_else(|| "doc: Clx range overflow".to_string())?;
    let clx = table
        .get(start..end)
        .ok_or_else(|| "doc: Clx range is outside the table stream".to_string())?;

    let mut pos = 0usize;
    while pos < clx.len() && clx[pos] == 0x01 {
        let size_pos = pos
            .checked_add(1)
            .ok_or_else(|| "doc: Prc offset overflow".to_string())?;
        let size_end = size_pos
            .checked_add(2)
            .ok_or_else(|| "doc: Prc offset overflow".to_string())?;
        let size_bytes = clx
            .get(size_pos..size_end)
            .ok_or_else(|| "doc: truncated Prc header".to_string())?;
        let skip = usize::from(u16::from_le_bytes([size_bytes[0], size_bytes[1]]));
        pos = size_end
            .checked_add(skip)
            .ok_or_else(|| "doc: Prc offset overflow".to_string())?;
        if pos > clx.len() {
            return Err("doc: Prc entry extends beyond the Clx".to_string());
        }
    }
    if clx.get(pos) != Some(&0x02) {
        return Err("doc: Clx does not contain a Pcdt record".to_string());
    }
    pos += 1;
    let lcb_end = pos
        .checked_add(4)
        .ok_or_else(|| "doc: Pcdt offset overflow".to_string())?;
    let lcb_bytes = clx
        .get(pos..lcb_end)
        .ok_or_else(|| "doc: truncated Pcdt length".to_string())?;
    let plc_len =
        u32::from_le_bytes([lcb_bytes[0], lcb_bytes[1], lcb_bytes[2], lcb_bytes[3]]) as usize;
    let plc_end = lcb_end
        .checked_add(plc_len)
        .ok_or_else(|| "doc: Pcdt range overflow".to_string())?;
    let plc = clx
        .get(lcb_end..plc_end)
        .ok_or_else(|| "doc: Pcdt extends beyond the Clx".to_string())?;
    if plc.len() < 4 {
        return Err("doc: Pcdt is shorter than one CP".to_string());
    }
    let remainder = plc.len() - 4;
    if remainder % 12 != 0 {
        return Err(format!(
            "doc: invalid Pcdt length {} (piece table must be 12*n + 4 bytes)",
            plc.len()
        ));
    }
    let piece_count = remainder / 12;
    if piece_count > MAX_DOC_PIECES {
        return Err(format!(
            "doc: piece count {piece_count} exceeds limit of {MAX_DOC_PIECES}"
        ));
    }
    let cp_array_len = (piece_count + 1)
        .checked_mul(4)
        .ok_or_else(|| "doc: CP array size overflow".to_string())?;
    let pieces_slice = plc
        .get(cp_array_len..)
        .ok_or_else(|| "doc: Pcdt CP array is truncated".to_string())?;

    let mut pieces = Vec::with_capacity(piece_count);
    for index in 0..piece_count {
        let cp_start = read_u32_at(plc, index * 4)
            .ok_or_else(|| "doc: CP array entry is truncated".to_string())?;
        let cp_end = read_u32_at(plc, (index + 1) * 4)
            .ok_or_else(|| "doc: CP array entry is truncated".to_string())?;
        if cp_end < cp_start {
            return Err(format!(
                "doc: piece {index} has decreasing CP range {cp_start}..{cp_end}"
            ));
        }
        let pcd_offset = index
            .checked_mul(8)
            .ok_or_else(|| "doc: PCD offset overflow".to_string())?;
        let pcd = pieces_slice
            .get(pcd_offset..pcd_offset + 8)
            .ok_or_else(|| "doc: PCD entry is truncated".to_string())?;
        let fc_raw = u32::from_le_bytes([pcd[2], pcd[3], pcd[4], pcd[5]]);
        let compressed = fc_raw & 0x4000_0000 != 0;
        let char_count = usize::try_from(cp_end - cp_start)
            .map_err(|_| "doc: piece character count exceeds addressable memory".to_string())?;
        let (offset, byte_len) = if compressed {
            let offset = usize::try_from((fc_raw & 0x3FFF_FFFF) / 2)
                .map_err(|_| "doc: piece offset exceeds addressable memory".to_string())?;
            (offset, char_count)
        } else {
            let offset = usize::try_from(fc_raw)
                .map_err(|_| "doc: piece offset exceeds addressable memory".to_string())?;
            let byte_len = char_count
                .checked_mul(2)
                .ok_or_else(|| "doc: piece length overflow".to_string())?;
            (offset, byte_len)
        };
        let piece_end = offset
            .checked_add(byte_len)
            .ok_or_else(|| "doc: piece range overflow".to_string())?;
        let raw = word
            .get(offset..piece_end)
            .ok_or_else(|| format!("doc: piece {index} text is outside WordDocument"))?;
        let text = if compressed {
            WINDOWS_1252.decode(raw).0.into_owned()
        } else {
            let units: Vec<u16> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|chunk| u16::from_le_bytes(*chunk))
                .collect();
            String::from_utf16_lossy(&units)
        };
        pieces.push(Piece {
            cp_start,
            cp_end,
            fc: fc_raw,
            compressed,
            text,
        });
    }
    Ok((pieces, piece_count))
}

fn read_summary_information(cfb: &Cfb<'_>) -> Option<Value> {
    let entry = cfb.find_entry("SummaryInformation")?;
    if entry.kind != crate::diff::cfb::CfbEntryKind::Stream {
        return None;
    }
    let bytes = cfb
        .read_stream_bounded(&entry.path, MAX_DOC_SUMMARY_STREAM_BYTES)
        .ok()?;
    parse_summary_information(&bytes).ok()
}

/// Parse a bounded OLE property-set stream (SummaryInformation) into a
/// deterministic flat metadata object.
pub(crate) fn parse_summary_information(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 48 {
        return Err("property set: stream is too short".to_string());
    }
    let byte_order = read_u16_at(bytes, 0).unwrap_or(0);
    if byte_order != 0xFFFE {
        return Err(format!(
            "property set: invalid byte order 0x{byte_order:04X}"
        ));
    }
    let set_count = read_u32_at(bytes, 24).unwrap_or(0);
    if set_count == 0 {
        return Err("property set: no property sets".to_string());
    }
    if set_count > 16 {
        return Err(format!("property set: set count {set_count} exceeds limit"));
    }
    let section_offset = read_u32_at(bytes, 44).unwrap_or(0) as usize;
    let section_header_end = section_offset
        .checked_add(8)
        .ok_or_else(|| "property set: section offset overflow".to_string())?;
    let header = bytes
        .get(section_offset..section_header_end)
        .ok_or_else(|| "property set: section header is out of bounds".to_string())?;
    let section_size = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let prop_count = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if prop_count > MAX_SUMMARY_PROPERTIES {
        return Err(format!(
            "property set: property count {prop_count} exceeds limit of {MAX_SUMMARY_PROPERTIES}"
        ));
    }
    let entries_start = section_header_end;
    let entries_len = prop_count
        .checked_mul(8)
        .ok_or_else(|| "property set: property entry table overflow".to_string())?;
    let entries_end = entries_start
        .checked_add(entries_len)
        .ok_or_else(|| "property set: property entry table overflow".to_string())?;
    if entries_end > bytes.len() {
        return Err("property set: property entry table is truncated".to_string());
    }
    let section_end = section_offset
        .checked_add(section_size)
        .map(|end| end.min(bytes.len()))
        .unwrap_or(bytes.len());
    let mut metadata = BTreeMap::new();
    for index in 0..prop_count {
        let entry_offset = entries_start
            .checked_add(index * 8)
            .ok_or_else(|| "property set: property entry offset overflow".to_string())?;
        let prop_id = read_u32_at(bytes, entry_offset)
            .ok_or_else(|| "property set: truncated property id".to_string())?;
        let prop_offset = read_u32_at(bytes, entry_offset + 4)
            .ok_or_else(|| "property set: truncated property offset".to_string())?
            as usize;
        let value_offset = section_offset
            .checked_add(prop_offset)
            .ok_or_else(|| "property set: property value offset overflow".to_string())?;
        if value_offset
            .checked_add(4)
            .is_none_or(|end| end > section_end || end > bytes.len())
        {
            continue;
        }
        let vt = read_u32_at(bytes, value_offset).unwrap_or(0xFFFF);
        let value = parse_variant_value(bytes, value_offset + 4, section_end, vt);
        if let Some(value) = value {
            let key = match summary_property_name(prop_id) {
                Some(name) => name.to_string(),
                None => format!("property_{prop_id}"),
            };
            metadata.insert(key, value);
        }
    }
    let metadata: Map<String, Value> = metadata.into_iter().collect();
    Ok(Value::Object(metadata))
}

fn parse_variant_value(bytes: &[u8], offset: usize, section_end: usize, vt: u32) -> Option<Value> {
    let type_low = vt & 0xFFFF;
    let slice = |start: usize, length: usize| -> Option<&[u8]> {
        let end = start.checked_add(length)?;
        if end > section_end || end > bytes.len() {
            return None;
        }
        bytes.get(start..end)
    };
    match type_low {
        0x001E => {
            let length_bytes = slice(offset, 4)?;
            let len = u32::from_le_bytes(length_bytes.try_into().ok()?) as usize;
            let start = offset.checked_add(4)?;
            let raw = slice(start, len)?;
            let mut trimmed = raw;
            while trimmed.last() == Some(&0) {
                trimmed = trimmed.get(..trimmed.len().saturating_sub(1))?;
            }
            let text = match std::str::from_utf8(trimmed) {
                Ok(text) => text.to_string(),
                Err(_) => WINDOWS_1252.decode(trimmed).0.into_owned(),
            };
            Some(Value::String(text))
        }
        0x001F => {
            let length_bytes = slice(offset, 4)?;
            let chars = u32::from_le_bytes(length_bytes.try_into().ok()?) as usize;
            let start = offset.checked_add(4)?;
            let byte_len = chars.checked_mul(2)?;
            let raw = slice(start, byte_len)?;
            let units: Vec<u16> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|chunk| u16::from_le_bytes(*chunk))
                .collect();
            let mut text = String::from_utf16_lossy(&units);
            while text.ends_with('\0') {
                text.pop();
            }
            Some(Value::String(text))
        }
        0x0040 => {
            let raw: [u8; 8] = slice(offset, 8)?.try_into().ok()?;
            filetime_to_iso(u64::from_le_bytes(raw)).map(Value::String)
        }
        0x0003 | 0x0013 => {
            let raw_bytes: [u8; 4] = slice(offset, 4)?.try_into().ok()?;
            let raw = u32::from_le_bytes(raw_bytes);
            if type_low == 0x0013 {
                Some(Value::from(u64::from(raw)))
            } else {
                Some(Value::from(i64::from(raw as i32)))
            }
        }
        0x0002 => {
            let raw = i16::from_le_bytes(slice(offset, 2)?.try_into().ok()?);
            Some(Value::from(i64::from(raw)))
        }
        0x000B => {
            let raw = u16::from_le_bytes(slice(offset, 2)?.try_into().ok()?);
            Some(Value::Bool(raw != 0))
        }
        _ => None,
    }
}

fn summary_property_name(id: u32) -> Option<&'static str> {
    Some(match id {
        2 => "title",
        3 => "subject",
        4 => "author",
        5 => "keywords",
        6 => "comments",
        7 => "template",
        8 => "last_saved_by",
        9 => "revision_number",
        10 => "total_editing_time",
        11 => "last_printed",
        12 => "create_time",
        13 => "last_saved_time",
        14 => "page_count",
        15 => "word_count",
        16 => "char_count",
        18 => "application_name",
        19 => "doc_security",
        _ => return None,
    })
}

fn read_u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let raw: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u16::from_le_bytes(raw))
}

fn read_u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let raw: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(raw))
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
#[path = "../../tests/unit/diff/legacy_doc.rs"]
pub(crate) mod tests;
