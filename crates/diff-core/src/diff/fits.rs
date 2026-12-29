//! Bounded, panic-safe FITS parser.
//!
//! Parses 2880-byte header blocks and 80-character keyword cards (including
//! CONTINUE strings), walks HDUs sequentially, computes checked data sizes
//! from BITPIX/NAXIS/NAXISn/PCOUNT/GCOUNT, hashes data slices directly and
//! summarizes primitive image statistics.

use crate::diff::tensor_stats::{Endian, ScalarType, summarize_raw};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const BLOCK_SIZE: usize = 2880;
const CARD_SIZE: usize = 80;
const MAX_HEADER_BYTES: usize = 16 * 1024 * 1024;
const MAX_HDUS: usize = 4096;
const MAX_STORED_KEYWORDS: usize = 4096;
const MAX_KEYWORD_MAP: usize = 4096;
const MAX_STORED_KEYWORDS_TOTAL: usize = 32_768;
const MAX_KEYWORD_MAP_TOTAL: usize = 32_768;
const MAX_NAXIS: usize = 999;
const MAX_CONTINUED_STRING_BYTES: usize = 64 * 1024;

struct HeaderInfo {
    keywords: Vec<Value>,
    keyword_map: BTreeMap<String, Value>,
    semantic: BTreeMap<String, Value>,
    keywords_truncated: bool,
    keyword_map_truncated: bool,
    header_bytes: usize,
    header_sha256: String,
    next_offset: usize,
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn json_f64(value: f64) -> Value {
    if value.is_finite() {
        Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    } else if value.is_nan() {
        Value::String("NaN".to_string())
    } else if value.is_sign_negative() {
        Value::String("-Infinity".to_string())
    } else {
        Value::String("Infinity".to_string())
    }
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while let Some((first, rest)) = bytes.split_first()
        && first.is_ascii_whitespace()
    {
        bytes = rest;
    }
    while let Some((last, rest)) = bytes.split_last()
        && last.is_ascii_whitespace()
    {
        bytes = rest;
    }
    bytes
}

fn trim_lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(trim_ascii(bytes)).into_owned()
}

fn is_semantic_keyword(keyword: &str) -> bool {
    if matches!(
        keyword,
        "SIMPLE"
            | "BITPIX"
            | "NAXIS"
            | "PCOUNT"
            | "GCOUNT"
            | "EXTEND"
            | "XTENSION"
            | "EXTNAME"
            | "EXTVER"
            | "BSCALE"
            | "BZERO"
            | "BLANK"
            | "BUNIT"
            | "DATAMIN"
            | "DATAMAX"
            | "OBJECT"
            | "ORIGIN"
            | "TELESCOP"
            | "INSTRUME"
            | "FILTER"
            | "EXPTIME"
    ) {
        return true;
    }
    if let Some(rest) = keyword.strip_prefix("NAXIS") {
        return !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit());
    }
    false
}

fn parse_keyword(card: &[u8]) -> Result<String, String> {
    if card.len() < CARD_SIZE {
        return Err("FITS: truncated header card".to_string());
    }
    let field = card.get(..8).unwrap_or(&[]);
    let mut end = field.len();
    while end > 0
        && field
            .get(end - 1)
            .is_some_and(|byte| *byte == b' ' || *byte == 0)
    {
        end -= 1;
    }
    let bytes = field.get(..end).unwrap_or(&[]);
    for byte in bytes {
        if !(byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.')) {
            return Err("FITS: invalid keyword character".to_string());
        }
    }
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn parse_quoted(field: &[u8]) -> Result<(String, usize), String> {
    let Some(first) = field.first() else {
        return Err("FITS: empty string value".to_string());
    };
    if *first != b'\'' {
        return Err("FITS: expected quoted string value".to_string());
    }
    let mut output = Vec::new();
    let mut index = 1usize;
    while index < field.len() {
        let byte = field[index];
        if byte == b'\'' {
            if field.get(index + 1) == Some(&b'\'') {
                output.push(b'\'');
                index += 2;
                continue;
            }
            let text = String::from_utf8_lossy(&output)
                .trim_end_matches(' ')
                .to_string();
            return Ok((text, index + 1));
        }
        output.push(byte);
        index += 1;
    }
    Err("FITS: unterminated string value".to_string())
}

fn parse_comment_field(field: &[u8]) -> String {
    let mut bytes = trim_ascii(field);
    if bytes.first() == Some(&b'/') {
        bytes = bytes.get(1..).unwrap_or(&[]);
    }
    String::from_utf8_lossy(trim_ascii(bytes)).into_owned()
}

fn parse_f64_text(raw: &str) -> Option<f64> {
    let normalized = raw.replace(['D', 'd'], "E");
    normalized
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn is_integer_text(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let digits = if bytes.first().is_some_and(|b| matches!(*b, b'+' | b'-')) {
        bytes.get(1..).unwrap_or(&[])
    } else {
        bytes
    };
    !digits.is_empty() && digits.iter().all(|byte| byte.is_ascii_digit())
}

fn parse_scalar_value(raw: &str) -> Result<Value, String> {
    if raw.is_empty() {
        return Ok(Value::Null);
    }
    if raw.eq_ignore_ascii_case("T") {
        return Ok(Value::Bool(true));
    }
    if raw.eq_ignore_ascii_case("F") {
        return Ok(Value::Bool(false));
    }
    if raw.starts_with('(') && raw.ends_with(')') {
        let inner = raw
            .get(1..raw.len().saturating_sub(1))
            .ok_or_else(|| "FITS: malformed complex value".to_string())?;
        let Some((real, imag)) = inner.split_once(',') else {
            return Err("FITS: malformed complex value".to_string());
        };
        let real = parse_f64_text(real.trim())
            .ok_or_else(|| "FITS: invalid complex real part".to_string())?;
        let imag = parse_f64_text(imag.trim())
            .ok_or_else(|| "FITS: invalid complex imaginary part".to_string())?;
        let mut object = Map::new();
        object.insert("real".to_string(), json_f64(real));
        object.insert("imag".to_string(), json_f64(imag));
        return Ok(Value::Object(object));
    }
    if is_integer_text(raw) {
        if let Ok(value) = raw.parse::<i64>() {
            return Ok(Value::from(value));
        }
        if !raw.starts_with('-')
            && let Ok(value) = raw.parse::<u64>()
        {
            return Ok(Value::from(value));
        }
        return parse_f64_text(raw)
            .map(json_f64)
            .ok_or_else(|| format!("FITS: invalid integer value '{raw}'"));
    }
    if raw.eq_ignore_ascii_case("NAN")
        || raw.eq_ignore_ascii_case("INF")
        || raw.eq_ignore_ascii_case("+INF")
        || raw.eq_ignore_ascii_case("-INF")
    {
        return Ok(Value::String(raw.to_ascii_uppercase()));
    }
    parse_f64_text(raw)
        .map(json_f64)
        .ok_or_else(|| format!("FITS: invalid card value '{raw}'"))
}

fn parse_value_card(card: &[u8]) -> Result<(Value, String), String> {
    let rest = card.get(10..).unwrap_or(&[]);
    let first_non_space = rest
        .iter()
        .position(|byte| *byte != b' ')
        .unwrap_or(rest.len());
    let field = rest.get(first_non_space..).unwrap_or(&[]);
    if field.first() == Some(&b'\'') {
        let (text, consumed) = parse_quoted(field)?;
        let comment = parse_comment_field(field.get(consumed..).unwrap_or(&[]));
        return Ok((Value::String(text), comment));
    }
    let fixed = card.get(10..30).unwrap_or(&[]);
    let trailing = card.get(30..).unwrap_or(&[]);
    let (value_region, comment_region): (&[u8], Vec<u8>) =
        if let Some(slash) = fixed.iter().position(|byte| *byte == b'/') {
            let mut comment = fixed.get(slash + 1..).unwrap_or(&[]).to_vec();
            comment.extend_from_slice(trailing);
            (fixed.get(..slash).unwrap_or(&[]), comment)
        } else {
            (fixed, trailing.to_vec())
        };
    let raw_bytes = trim_ascii(value_region);
    let raw =
        std::str::from_utf8(raw_bytes).map_err(|_| "FITS: non-UTF-8 card value".to_string())?;
    let value = parse_scalar_value(raw)?;
    let comment = parse_comment_field(&comment_region);
    Ok((value, comment))
}

fn append_continuation(existing: &mut String, chunk: &str) -> Result<(), String> {
    if existing.ends_with('&') {
        existing.pop();
    }
    if existing.len().saturating_add(chunk.len()) > MAX_CONTINUED_STRING_BYTES {
        return Err(format!(
            "FITS: continued string exceeds limit of {MAX_CONTINUED_STRING_BYTES} bytes"
        ));
    }
    existing.push_str(chunk);
    Ok(())
}

fn parse_header(
    bytes: &[u8],
    header_start: usize,
    stored_budget: &mut usize,
    map_budget: &mut usize,
) -> Result<HeaderInfo, String> {
    let max_cards = MAX_HEADER_BYTES / CARD_SIZE;
    let mut card_index = 0usize;
    let mut keywords: Vec<Value> = Vec::new();
    let mut keyword_map: BTreeMap<String, Value> = BTreeMap::new();
    let mut semantic: BTreeMap<String, Value> = BTreeMap::new();
    let mut keywords_truncated = false;
    let mut keyword_map_truncated = false;
    let mut last_string: Option<(String, Option<usize>)> = None;
    let cards_through_end;

    loop {
        if card_index >= max_cards {
            return Err(format!(
                "FITS: header exceeds limit of {MAX_HEADER_BYTES} bytes"
            ));
        }
        let offset = header_start
            .checked_add(card_index.saturating_mul(CARD_SIZE))
            .ok_or_else(|| "FITS: header offset overflow".to_string())?;
        let card = bytes
            .get(offset..offset.saturating_add(CARD_SIZE))
            .ok_or_else(|| "FITS: truncated header block (missing END card)".to_string())?;
        let keyword = parse_keyword(card)?;
        if keyword == "END" {
            cards_through_end = card_index + 1;
            break;
        }
        if keyword.is_empty() {
            last_string = None;
            card_index += 1;
            continue;
        }
        if keyword == "CONTINUE" {
            let field = if card.get(8) == Some(&b'=') {
                card.get(10..).unwrap_or(&[])
            } else {
                card.get(8..).unwrap_or(&[])
            };
            let first_non_space = field
                .iter()
                .position(|byte| *byte != b' ')
                .unwrap_or(field.len());
            let trimmed_field = field.get(first_non_space..).unwrap_or(&[]);
            let chunk = if trimmed_field.first() == Some(&b'\'') {
                parse_quoted(trimmed_field)?.0
            } else {
                String::from_utf8_lossy(trim_ascii(field)).into_owned()
            };
            let Some((previous_keyword, stored_index)) = last_string.clone() else {
                return Err("FITS: CONTINUE without a preceding string value".to_string());
            };
            if let Some(index) = stored_index
                && let Some(Value::String(existing)) = keywords
                    .get_mut(index)
                    .and_then(|entry| entry.get_mut("value"))
            {
                append_continuation(existing, &chunk)?;
            }
            if let Some(Value::String(existing)) = keyword_map.get_mut(&previous_keyword) {
                append_continuation(existing, &chunk)?;
            }
            if is_semantic_keyword(&previous_keyword)
                && let Some(Value::String(existing)) = semantic.get_mut(&previous_keyword)
            {
                append_continuation(existing, &chunk)?;
            }
            card_index += 1;
            continue;
        }
        if card.get(8) == Some(&b'=') {
            let (value, comment) = parse_value_card(card)?;
            let mut stored_index = None;
            if *stored_budget > 0 && keywords.len() < MAX_STORED_KEYWORDS {
                let mut entry = Map::new();
                entry.insert("keyword".to_string(), Value::String(keyword.clone()));
                entry.insert("value".to_string(), value.clone());
                if !comment.is_empty() {
                    entry.insert("comment".to_string(), Value::String(comment));
                }
                keywords.push(Value::Object(entry));
                *stored_budget -= 1;
                stored_index = Some(keywords.len().saturating_sub(1));
            } else {
                keywords_truncated = true;
            }
            if keyword_map.contains_key(&keyword) {
                keyword_map.insert(keyword.clone(), value.clone());
            } else if *map_budget > 0 && keyword_map.len() < MAX_KEYWORD_MAP {
                *map_budget -= 1;
                keyword_map.insert(keyword.clone(), value.clone());
            } else {
                keyword_map_truncated = true;
            }
            if is_semantic_keyword(&keyword) {
                semantic.insert(keyword.clone(), value.clone());
            }
            if matches!(value, Value::String(_)) {
                last_string = Some((keyword, stored_index));
            } else {
                last_string = None;
            }
        } else {
            let text = trim_lossy(card.get(8..).unwrap_or(&[]));
            if *stored_budget > 0 && keywords.len() < MAX_STORED_KEYWORDS {
                let mut entry = Map::new();
                entry.insert("keyword".to_string(), Value::String(keyword));
                entry.insert("text".to_string(), Value::String(text));
                keywords.push(Value::Object(entry));
                *stored_budget -= 1;
            } else {
                keywords_truncated = true;
            }
            last_string = None;
        }
        card_index += 1;
    }

    let consumed_bytes = cards_through_end
        .checked_mul(CARD_SIZE)
        .ok_or_else(|| "FITS: header size overflow".to_string())?;
    let header_bytes = if consumed_bytes == 0 {
        0
    } else {
        consumed_bytes
            .checked_add(BLOCK_SIZE - 1)
            .map(|value| (value / BLOCK_SIZE) * BLOCK_SIZE)
            .ok_or_else(|| "FITS: header size overflow".to_string())?
    };
    let header_end = header_start
        .checked_add(header_bytes)
        .filter(|header_end| *header_end <= bytes.len())
        .ok_or_else(|| {
            format!(
                "FITS: truncated header padding at offset {header_start}: need {header_bytes} bytes"
            )
        })?;
    let header_slice = bytes
        .get(header_start..header_end)
        .ok_or_else(|| "FITS: truncated header".to_string())?;
    let header_sha256 = hex_digest(header_slice);

    Ok(HeaderInfo {
        keywords,
        keyword_map,
        semantic,
        keywords_truncated,
        keyword_map_truncated,
        header_bytes,
        header_sha256,
        next_offset: header_end,
    })
}

fn round_up_2880(bytes: u64) -> Option<u64> {
    if bytes == 0 {
        return Some(0);
    }
    let block = BLOCK_SIZE as u64;
    bytes
        .checked_add(block - 1)
        .map(|value| (value / block) * block)
}

fn semantic_u64(semantic: &BTreeMap<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match semantic.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => {
            if let Some(value) = number.as_u64() {
                Ok(Some(value))
            } else if let Some(value) = number.as_i64() {
                if value >= 0 {
                    Ok(Some(value as u64))
                } else {
                    Err(format!("FITS: keyword {key} must be non-negative"))
                }
            } else {
                Err(format!("FITS: keyword {key} is not an integer"))
            }
        }
        Some(_) => Err(format!("FITS: keyword {key} is not an integer")),
    }
}

fn parse_hdu(
    bytes: &[u8],
    header_start: usize,
    index: usize,
    stored_budget: &mut usize,
    map_budget: &mut usize,
) -> Result<(Value, usize), String> {
    let header = parse_header(bytes, header_start, stored_budget, map_budget)?;
    let semantic = &header.semantic;

    let mut hdu = Map::new();
    hdu.insert("index".to_string(), Value::from(index as u64));
    hdu.insert(
        "header_offset".to_string(),
        Value::from(header_start as u64),
    );
    hdu.insert(
        "header_bytes".to_string(),
        Value::from(header.header_bytes as u64),
    );
    hdu.insert(
        "header_cards".to_string(),
        Value::from((header.header_bytes / CARD_SIZE) as u64),
    );
    hdu.insert(
        "header_sha256".to_string(),
        Value::String(header.header_sha256.clone()),
    );
    let keyword_map = header
        .keyword_map
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<Map<String, Value>>();
    hdu.insert("keyword_map".to_string(), Value::Object(keyword_map));
    if header.keyword_map_truncated {
        hdu.insert("keyword_map_truncated".to_string(), Value::Bool(true));
    }
    if header.keywords_truncated {
        hdu.insert("keywords_truncated".to_string(), Value::Bool(true));
    }
    hdu.insert("keywords".to_string(), Value::Array(header.keywords));

    let hdu_type = if index == 0 {
        if semantic.get("SIMPLE").and_then(Value::as_bool) != Some(true) {
            return Err("FITS: primary header missing SIMPLE = T".to_string());
        }
        let extend = semantic
            .get("EXTEND")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        hdu.insert("extend".to_string(), Value::Bool(extend));
        "primary"
    } else {
        let xtension = semantic
            .get("XTENSION")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("FITS: extension HDU {index} missing XTENSION"))?;
        hdu.insert(
            "xtension".to_string(),
            Value::String(xtension.trim().to_string()),
        );
        if let Some(extname) = semantic.get("EXTNAME").and_then(Value::as_str) {
            hdu.insert(
                "extname".to_string(),
                Value::String(extname.trim().to_string()),
            );
        }
        if let Some(extver) = semantic.get("EXTVER") {
            hdu.insert("extver".to_string(), extver.clone());
        }
        match xtension.trim().to_ascii_uppercase().as_str() {
            "IMAGE" => "image",
            "BINTABLE" => "binary_table",
            "TABLE" | "A3DTABLE" => "ascii_table",
            _ => "extension",
        }
    };
    hdu.insert("hdu_type".to_string(), Value::String(hdu_type.to_string()));

    let bitpix = semantic
        .get("BITPIX")
        .and_then(Value::as_i64)
        .ok_or_else(|| "FITS: missing or invalid BITPIX".to_string())?;
    if !matches!(bitpix, 8 | 16 | 32 | 64 | -32 | -64) {
        return Err(format!("FITS: unsupported BITPIX {bitpix}"));
    }
    let naxis =
        semantic_u64(semantic, "NAXIS")?.ok_or_else(|| "FITS: missing NAXIS".to_string())?;
    if naxis > MAX_NAXIS as u64 {
        return Err(format!("FITS: NAXIS {naxis} exceeds limit {MAX_NAXIS}"));
    }
    let naxis = naxis as usize;
    let mut axes = Vec::with_capacity(naxis);
    let mut product: u64 = if naxis == 0 { 0 } else { 1 };
    for axis in 1..=naxis {
        let key = format!("NAXIS{axis}");
        let length =
            semantic_u64(semantic, &key)?.ok_or_else(|| format!("FITS: missing keyword {key}"))?;
        product = product
            .checked_mul(length)
            .ok_or_else(|| "FITS: NAXIS axis product overflow".to_string())?;
        axes.push(Value::from(length));
    }
    let pcount = semantic_u64(semantic, "PCOUNT")?.unwrap_or(0);
    let gcount = semantic_u64(semantic, "GCOUNT")?.unwrap_or(1);
    let total_values = gcount
        .checked_mul(
            pcount
                .checked_add(product)
                .ok_or_else(|| "FITS: data element count overflow".to_string())?,
        )
        .ok_or_else(|| "FITS: data element count overflow".to_string())?;
    let bytes_per_value = bitpix.unsigned_abs() / 8;
    let data_bytes = total_values
        .checked_mul(bytes_per_value)
        .ok_or_else(|| "FITS: data byte size overflow".to_string())?;
    let padded_bytes =
        round_up_2880(data_bytes).ok_or_else(|| "FITS: padded data size overflow".to_string())?;
    let data_offset = header.next_offset;
    let data_end_u64 = (data_offset as u64)
        .checked_add(padded_bytes)
        .ok_or_else(|| "FITS: data end offset overflow".to_string())?;
    let data_end = usize::try_from(data_end_u64)
        .map_err(|_| "FITS: data end offset exceeds address space".to_string())?;
    if data_end > bytes.len() {
        return Err(format!(
            "FITS: truncated data in HDU {index}: declared {data_bytes} bytes (padded {padded_bytes}) at offset {data_offset}, file has {} bytes",
            bytes.len()
        ));
    }
    let data_len_usize = usize::try_from(data_bytes)
        .map_err(|_| "FITS: data length exceeds address space".to_string())?;
    let data_slice = bytes
        .get(data_offset..data_offset.saturating_add(data_len_usize))
        .ok_or_else(|| "FITS: truncated data slice".to_string())?;
    let data_sha256 = hex_digest(data_slice);

    let data_class = if index == 0 {
        if naxis > 0 { "image" } else { "none" }
    } else if hdu_type == "image" {
        "image"
    } else if hdu_type == "binary_table" {
        "binary_table"
    } else if hdu_type == "ascii_table" {
        "ascii_table"
    } else {
        "unknown"
    };
    hdu.insert(
        "data_class".to_string(),
        Value::String(data_class.to_string()),
    );
    hdu.insert("bitpix".to_string(), Value::from(bitpix));
    hdu.insert("naxis".to_string(), Value::from(naxis as u64));
    hdu.insert("axes".to_string(), Value::Array(axes));
    hdu.insert("pcount".to_string(), Value::from(pcount));
    hdu.insert("gcount".to_string(), Value::from(gcount));
    hdu.insert("data_offset".to_string(), Value::from(data_offset as u64));
    hdu.insert("data_bytes".to_string(), Value::from(data_bytes));
    hdu.insert("data_padded_bytes".to_string(), Value::from(padded_bytes));
    hdu.insert("data_sha256".to_string(), Value::String(data_sha256));

    if data_class == "image" {
        let scalar = match bitpix {
            8 => Some(ScalarType::U8),
            16 => Some(ScalarType::I16),
            32 => Some(ScalarType::I32),
            64 => Some(ScalarType::I64),
            -32 => Some(ScalarType::F32),
            -64 => Some(ScalarType::F64),
            _ => None,
        };
        if let Some(scalar) = scalar
            && let Some(stats) = summarize_raw(data_slice, scalar, Endian::Big)
        {
            hdu.insert(
                "scalar_type".to_string(),
                Value::String(scalar.label().to_string()),
            );
            hdu.insert("stats".to_string(), stats);
        }
    }

    Ok((Value::Object(hdu), data_end))
}

/// Parse a FITS file (primary HDU plus sequential extension HDUs).
pub fn parse_fits(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < BLOCK_SIZE {
        return Err("FITS: file is shorter than one 2880-byte header block".to_string());
    }
    let mut stored_budget = MAX_STORED_KEYWORDS_TOTAL;
    let mut map_budget = MAX_KEYWORD_MAP_TOTAL;
    let mut hdus = Vec::new();
    let mut offset = 0usize;
    let mut index = 0usize;
    while offset < bytes.len() {
        if index >= MAX_HDUS {
            return Err(format!("FITS: HDU count exceeds limit {MAX_HDUS}"));
        }
        let (hdu, next_offset) =
            parse_hdu(bytes, offset, index, &mut stored_budget, &mut map_budget)?;
        hdus.push(hdu);
        if next_offset <= offset {
            return Err("FITS: HDU parser made no progress".to_string());
        }
        offset = next_offset;
        index += 1;
    }
    if hdus.is_empty() {
        return Err("FITS: no HDUs found".to_string());
    }
    let mut image_hdus = 0u64;
    let mut table_hdus = 0u64;
    let mut total_data_bytes = 0u64;
    for hdu in &hdus {
        if hdu.get("data_class").and_then(Value::as_str) == Some("image") {
            image_hdus += 1;
        }
        if matches!(
            hdu.get("data_class").and_then(Value::as_str),
            Some("binary_table") | Some("ascii_table")
        ) {
            table_hdus += 1;
        }
        if let Some(bytes) = hdu.get("data_bytes").and_then(Value::as_u64) {
            total_data_bytes = total_data_bytes.saturating_add(bytes);
        }
    }
    let mut summary = Map::new();
    summary.insert("hdu_count".to_string(), Value::from(hdus.len() as u64));
    summary.insert("image_hdus".to_string(), Value::from(image_hdus));
    summary.insert("table_hdus".to_string(), Value::from(table_hdus));
    summary.insert(
        "total_data_bytes".to_string(),
        Value::from(total_data_bytes),
    );

    let mut output = Map::new();
    output.insert("format".to_string(), Value::String("fits".to_string()));
    output.insert("file_size".to_string(), Value::from(bytes.len() as u64));
    output.insert("hdu_count".to_string(), Value::from(hdus.len() as u64));
    output.insert("hdus".to_string(), Value::Array(hdus));
    output.insert("summary".to_string(), Value::Object(summary));
    Ok(Value::Object(output))
}

fn primary_card_is_valid(card: &[u8]) -> bool {
    if card.len() < CARD_SIZE {
        return false;
    }
    if card.get(..6) != Some(b"SIMPLE".as_slice()) || card.get(8) != Some(&b'=') {
        return false;
    }
    let keyword = match parse_keyword(card) {
        Ok(keyword) => keyword,
        Err(_) => return false,
    };
    if keyword != "SIMPLE" {
        return false;
    }
    if card.get(8) != Some(&b'=') {
        return false;
    }
    let Some(value_field) = card.get(10..30) else {
        return false;
    };
    let trimmed = trim_ascii(value_field);
    trimmed == b"T" || trimmed == b"t"
}

/// Detection helper for the primary FITS header card.
pub(crate) fn looks_like_fits(bytes: &[u8]) -> bool {
    match bytes.get(..CARD_SIZE) {
        Some(card) => primary_card_is_valid(card),
        None => false,
    }
}

/// Extension fallback validation: primary card plus an END card inside the
/// bounded detection window.
pub(crate) fn looks_like_fits_structure(bytes: &[u8]) -> bool {
    if bytes.len() < BLOCK_SIZE {
        return false;
    }
    let Some(first_card) = bytes.get(..CARD_SIZE) else {
        return false;
    };
    if first_card
        .get(..6)
        .is_none_or(|prefix| !prefix.eq_ignore_ascii_case(b"SIMPLE"))
        || first_card.get(8) != Some(&b'=')
    {
        return false;
    }
    let Ok(keyword) = parse_keyword(first_card) else {
        return false;
    };
    if !keyword.eq_ignore_ascii_case("SIMPLE") || first_card.get(8) != Some(&b'=') {
        return false;
    }
    let Some(value_field) = first_card.get(10..30) else {
        return false;
    };
    let trimmed = trim_ascii(value_field);
    if trimmed != b"T" && trimmed != b"t" {
        return false;
    }
    let limit = bytes.len().min(128 * 1024).min(MAX_HEADER_BYTES);
    let mut offset = 0usize;
    while offset.saturating_add(CARD_SIZE) <= limit {
        let Some(card) = bytes.get(offset..offset + CARD_SIZE) else {
            break;
        };
        if let Ok(keyword) = parse_keyword(card)
            && keyword.eq_ignore_ascii_case("END")
        {
            return true;
        }
        offset += CARD_SIZE;
    }
    false
}

#[cfg(test)]
#[path = "../../tests/unit/diff/fits.rs"]
mod tests;
