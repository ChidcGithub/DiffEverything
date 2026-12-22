//! Semantic parsers for lightweight text formats (JSON Lines, properties/.env,
//! subtitles and Markdown).
//!
//! Each parser is deliberately bounded and returns `Err(String)` for malformed
//! input so callers can fall back to a plain text diff.

use serde_json::{Map, Value};

const MAX_JSONL_LINES: usize = 1_000_000;
const MAX_PROPERTIES_LINES: usize = 1_000_000;
const MAX_SUBTITLE_CUES: usize = 1_000_000;
const MAX_MARKDOWN_LINES: usize = 1_000_000;
const MAX_MARKDOWN_BLOCKS: usize = 1_000_000;

fn decode_utf8<'a>(bytes: &'a [u8], label: &str) -> Result<&'a str, String> {
    let text =
        std::str::from_utf8(bytes).map_err(|error| format!("{label}: invalid UTF-8: {error}"))?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(text))
}

fn strip_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n').map(strip_cr).collect()
}

fn string_value(value: impl Into<String>) -> Value {
    Value::String(value.into())
}

// ---------------------------------------------------------------------------
// JSON Lines
// ---------------------------------------------------------------------------

pub fn parse_json_lines(bytes: &[u8]) -> Result<Value, String> {
    let text = decode_utf8(bytes, "JSON Lines")?;
    let mut values = Vec::new();

    for (index, raw_line) in text.split('\n').enumerate() {
        let line_number = index + 1;
        if index >= MAX_JSONL_LINES {
            return Err(format!("JSON Lines: input exceeds {MAX_JSONL_LINES} lines"));
        }
        let line = strip_cr(raw_line);
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|error| format!("JSON Lines line {line_number}: {error}"))?;
        values.push(value);
    }

    Ok(Value::Array(values))
}

// ---------------------------------------------------------------------------
// Java .properties / .env
// ---------------------------------------------------------------------------

fn is_prop_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\u{000c}')
}

fn split_properties_continuation(line: &str) -> (&str, bool) {
    let trailing_backslashes = line.chars().rev().take_while(|&c| c == '\\').count();
    if trailing_backslashes % 2 == 1 {
        (&line[..line.len() - 1], true)
    } else {
        (line, false)
    }
}

fn strip_export_prefix(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("export")?;
    let first = rest.chars().next()?;
    if is_prop_ws(first) {
        Some(rest.trim_start_matches(is_prop_ws))
    } else {
        None
    }
}

fn read_hex4(chars: &[char], start: usize, line_number: usize) -> Result<u32, String> {
    if start + 4 > chars.len() {
        return Err(format!(
            "Properties line {line_number}: truncated \\u escape"
        ));
    }
    let mut code = 0u32;
    for &ch in &chars[start..start + 4] {
        let digit = ch.to_digit(16).ok_or_else(|| {
            format!("Properties line {line_number}: invalid hex digit in \\u escape")
        })?;
        code = code * 16 + digit;
    }
    Ok(code)
}

fn decode_unicode_escape(
    chars: &[char],
    start: usize,
    line_number: usize,
) -> Result<(char, usize), String> {
    let high = read_hex4(chars, start, line_number)?;
    if (0xD800..=0xDBFF).contains(&high) {
        let next = start + 4;
        if next + 6 <= chars.len() && chars[next] == '\\' && chars[next + 1] == 'u' {
            let low = read_hex4(chars, next + 2, line_number)?;
            if (0xDC00..=0xDFFF).contains(&low) {
                let code = 0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                let ch = char::from_u32(code).ok_or_else(|| {
                    format!("Properties line {line_number}: invalid Unicode escape")
                })?;
                return Ok((ch, next + 6));
            }
        }
        return Err(format!(
            "Properties line {line_number}: unpaired Unicode surrogate escape"
        ));
    }
    if (0xDC00..=0xDFFF).contains(&high) {
        return Err(format!(
            "Properties line {line_number}: unpaired Unicode surrogate escape"
        ));
    }
    let ch = char::from_u32(high)
        .ok_or_else(|| format!("Properties line {line_number}: invalid Unicode escape"))?;
    Ok((ch, start + 4))
}

fn push_property_escape(
    esc: char,
    chars: &[char],
    next_index: usize,
    out: &mut String,
    line_number: usize,
) -> Result<usize, String> {
    let new_index = match esc {
        'n' => {
            out.push('\n');
            next_index
        }
        't' => {
            out.push('\t');
            next_index
        }
        'r' => {
            out.push('\r');
            next_index
        }
        'f' => {
            out.push('\u{000c}');
            next_index
        }
        '\\' => {
            out.push('\\');
            next_index
        }
        '=' => {
            out.push('=');
            next_index
        }
        ':' => {
            out.push(':');
            next_index
        }
        '#' => {
            out.push('#');
            next_index
        }
        '!' => {
            out.push('!');
            next_index
        }
        '"' => {
            out.push('"');
            next_index
        }
        '\'' => {
            out.push('\'');
            next_index
        }
        ' ' => {
            out.push(' ');
            next_index
        }
        'u' => {
            let (decoded, new_index) = decode_unicode_escape(chars, next_index, line_number)?;
            out.push(decoded);
            new_index
        }
        other => {
            out.push(other);
            next_index
        }
    };
    Ok(new_index)
}

fn decode_properties_escapes(raw: &str, line_number: usize) -> Result<String, String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch != '\\' {
            out.push(ch);
            index += 1;
            continue;
        }
        index += 1;
        if index >= chars.len() {
            break;
        }
        let esc = chars[index];
        index += 1;
        index = push_property_escape(esc, &chars, index, &mut out, line_number)?;
    }
    Ok(out)
}

fn trim_unescaped_trailing_property_ws(raw: &str) -> &str {
    let chars: Vec<(usize, char)> = raw.char_indices().collect();
    if chars.is_empty() {
        return raw;
    }
    let mut end = chars.len();
    while end > 0 {
        let (_, ch) = chars[end - 1];
        if !is_prop_ws(ch) {
            break;
        }
        let mut backslashes = 0usize;
        let mut cursor = end - 1;
        while cursor > 0 && chars[cursor - 1].1 == '\\' {
            backslashes += 1;
            cursor -= 1;
        }
        if backslashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    if end == chars.len() {
        return raw;
    }
    let byte_end = chars[end].0;
    &raw[..byte_end]
}

fn parse_properties_quoted_value(
    raw: &str,
    line_number: usize,
) -> Result<(String, String), String> {
    let chars: Vec<char> = raw.chars().collect();
    let quote = chars[0];
    let mut out = String::new();
    let mut index = 1usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == quote {
            let trailing: String = chars[index + 1..].iter().collect();
            return Ok((out, trailing));
        }
        if ch == '\\' {
            index += 1;
            if index >= chars.len() {
                return Err(format!(
                    "Properties line {line_number}: unterminated escape in quoted value"
                ));
            }
            let esc = chars[index];
            index += 1;
            index = push_property_escape(esc, &chars, index, &mut out, line_number)?;
        } else {
            out.push(ch);
            index += 1;
        }
    }
    Err(format!(
        "Properties line {line_number}: unterminated quoted value"
    ))
}

fn parse_properties_logical_line(
    logical: &str,
    line_number: usize,
    out: &mut Map<String, Value>,
) -> Result<(), String> {
    let mut line = logical.trim_start_matches(is_prop_ws);
    if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
        return Ok(());
    }
    if let Some(rest) = strip_export_prefix(line) {
        line = rest;
    }
    if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
        return Ok(());
    }

    let mut key_end = line.len();
    let mut value_start = line.len();
    let mut found_separator = false;
    let mut escaped = false;
    let mut iter = line.char_indices().peekable();

    while let Some((index, ch)) = iter.next() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '=' || ch == ':' {
            key_end = index;
            let mut cursor = index + ch.len_utf8();
            while let Some(&(next_index, next_ch)) = iter.peek() {
                if is_prop_ws(next_ch) {
                    iter.next();
                    cursor = next_index + next_ch.len_utf8();
                } else {
                    break;
                }
            }
            value_start = cursor;
            found_separator = true;
            break;
        }
        if is_prop_ws(ch) {
            key_end = index;
            let mut cursor = index + ch.len_utf8();
            while let Some(&(next_index, next_ch)) = iter.peek() {
                if is_prop_ws(next_ch) {
                    iter.next();
                    cursor = next_index + next_ch.len_utf8();
                } else {
                    break;
                }
            }
            if let Some(&(next_index, next_ch)) = iter.peek()
                && (next_ch == '=' || next_ch == ':')
            {
                iter.next();
                cursor = next_index + next_ch.len_utf8();
                while let Some(&(after_index, after_ch)) = iter.peek() {
                    if is_prop_ws(after_ch) {
                        iter.next();
                        cursor = after_index + after_ch.len_utf8();
                    } else {
                        break;
                    }
                }
            }
            value_start = cursor;
            found_separator = true;
            break;
        }
    }

    if !found_separator {
        key_end = line.len();
        value_start = line.len();
    }

    let key_raw = &line[..key_end];
    if key_raw.is_empty() {
        return Err(format!("Properties line {line_number}: empty key"));
    }
    let key = decode_properties_escapes(key_raw, line_number)?;

    let value_raw = &line[value_start..];
    let value = if value_raw.starts_with('"') || value_raw.starts_with('\'') {
        let (quoted, trailing) = parse_properties_quoted_value(value_raw, line_number)?;
        let trailing = trailing.trim_start_matches(is_prop_ws);
        if !trailing.is_empty() && !trailing.starts_with('#') && !trailing.starts_with('!') {
            return Err(format!(
                "Properties line {line_number}: unexpected trailing text after quoted value"
            ));
        }
        quoted
    } else {
        let trimmed = trim_unescaped_trailing_property_ws(value_raw);
        decode_properties_escapes(trimmed, line_number)?
    };

    out.insert(key, Value::String(value));
    Ok(())
}

pub fn parse_properties(bytes: &[u8]) -> Result<Value, String> {
    let text = decode_utf8(bytes, "Properties")?;
    let mut raw_lines = Vec::new();
    for line in text.split('\n') {
        if raw_lines.len() >= MAX_PROPERTIES_LINES {
            return Err(format!(
                "Properties: input exceeds {MAX_PROPERTIES_LINES} lines"
            ));
        }
        raw_lines.push(strip_cr(line));
    }

    let mut out = Map::new();
    let mut index = 0usize;
    while index < raw_lines.len() {
        let line_number = index + 1;
        let first_line = raw_lines[index];
        let trimmed = first_line.trim_start_matches(is_prop_ws);
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
            index += 1;
            continue;
        }

        let mut logical = String::new();
        let mut first_part = true;
        let mut current = first_line;
        loop {
            let (content, continues) = split_properties_continuation(current);
            if first_part {
                logical.push_str(content);
                first_part = false;
            } else {
                logical.push_str(content.trim_start_matches(is_prop_ws));
            }
            if continues && index + 1 < raw_lines.len() {
                index += 1;
                current = raw_lines[index];
                continue;
            }
            break;
        }
        index += 1;

        parse_properties_logical_line(&logical, line_number, &mut out)?;
    }

    Ok(Value::Object(out))
}

// ---------------------------------------------------------------------------
// Subtitles: SRT, WebVTT, ASS/SSA
// ---------------------------------------------------------------------------

fn parse_unsigned(token: &str) -> Result<u64, String> {
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("invalid number '{token}'"));
    }
    token
        .parse::<u64>()
        .map_err(|_| format!("invalid number '{token}'"))
}

fn parse_timestamp_ms(token: &str) -> Result<u64, String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("empty timestamp".to_string());
    }
    let parts: Vec<&str> = token.split(':').collect();
    let (hours, minutes, seconds_part) = match parts.as_slice() {
        [minutes, seconds] => (0u64, parse_unsigned(minutes)?, *seconds),
        [hours, minutes, seconds] => (parse_unsigned(hours)?, parse_unsigned(minutes)?, *seconds),
        _ => return Err(format!("invalid timestamp '{token}'")),
    };
    if minutes >= 60 {
        return Err(format!("invalid timestamp '{token}'"));
    }
    let (seconds_str, fraction) = match seconds_part.find(['.', ',']) {
        Some(position) => (
            &seconds_part[..position],
            Some(&seconds_part[position + 1..]),
        ),
        None => (seconds_part, None),
    };
    let seconds = parse_unsigned(seconds_str)?;
    if seconds >= 60 {
        return Err(format!("invalid timestamp '{token}'"));
    }
    let millis = match fraction {
        None => 0u64,
        Some(fraction) => {
            if fraction.is_empty()
                || fraction.len() > 3
                || !fraction.chars().all(|c| c.is_ascii_digit())
            {
                return Err(format!("invalid timestamp '{token}'"));
            }
            let value = parse_unsigned(fraction)?;
            match fraction.len() {
                1 => value * 100,
                2 => value * 10,
                _ => value,
            }
        }
    };
    let total = hours
        .checked_mul(3_600_000)
        .and_then(|value| value.checked_add(minutes * 60_000))
        .and_then(|value| value.checked_add(seconds * 1_000))
        .and_then(|value| value.checked_add(millis))
        .ok_or_else(|| format!("timestamp overflow '{token}'"))?;
    Ok(total)
}

fn format_timestamp_ms(ms: u64) -> String {
    let hours = ms / 3_600_000;
    let remainder = ms % 3_600_000;
    let minutes = remainder / 60_000;
    let remainder = remainder % 60_000;
    let seconds = remainder / 1_000;
    let millis = remainder % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
}

fn parse_vtt_settings(settings: &str) -> Map<String, Value> {
    let mut map = Map::new();
    for token in settings.split_whitespace() {
        if let Some((key, value)) = token.split_once(':')
            && !key.is_empty()
        {
            map.insert(key.to_string(), Value::String(value.to_string()));
        }
    }
    map
}

type ParsedTiming = (String, String, Option<Map<String, Value>>);

fn parse_timing_line(
    line: &str,
    line_number: usize,
    format: &str,
    parse_settings: bool,
) -> Result<ParsedTiming, String> {
    let (left, right) = line
        .split_once("-->")
        .ok_or_else(|| format!("{format} line {line_number}: missing '-->' in timing line"))?;
    let start_ms = parse_timestamp_ms(left).map_err(|error| {
        format!("{format} line {line_number}: invalid start timestamp: {error}")
    })?;
    let mut tokens = right.split_whitespace();
    let end_token = tokens
        .next()
        .ok_or_else(|| format!("{format} line {line_number}: missing end timestamp"))?;
    let end_ms = parse_timestamp_ms(end_token)
        .map_err(|error| format!("{format} line {line_number}: invalid end timestamp: {error}"))?;
    if end_ms < start_ms {
        return Err(format!(
            "{format} line {line_number}: end timestamp precedes start timestamp"
        ));
    }
    let settings = if parse_settings {
        let remainder = tokens.collect::<Vec<_>>().join(" ");
        if remainder.is_empty() {
            None
        } else {
            let parsed = parse_vtt_settings(&remainder);
            if parsed.is_empty() {
                None
            } else {
                Some(parsed)
            }
        }
    } else {
        None
    };
    Ok((
        format_timestamp_ms(start_ms),
        format_timestamp_ms(end_ms),
        settings,
    ))
}

fn join_subtitle_text(lines: &[&str]) -> String {
    let joined = lines
        .iter()
        .map(|line| line.trim_end())
        .collect::<Vec<_>>()
        .join("\n");
    joined.trim().to_string()
}

fn cues_object(cues: Vec<Value>) -> Value {
    let mut root = Map::new();
    root.insert("cues".to_string(), Value::Array(cues));
    Value::Object(root)
}

fn cue_object(
    start: String,
    end: String,
    text: String,
    speaker: Option<String>,
    style: Option<String>,
    settings: Option<Map<String, Value>>,
) -> Value {
    let mut cue = Map::new();
    cue.insert("start".to_string(), Value::String(start));
    cue.insert("end".to_string(), Value::String(end));
    cue.insert("text".to_string(), Value::String(text));
    if let Some(speaker) = speaker.filter(|value| !value.is_empty()) {
        cue.insert("speaker".to_string(), Value::String(speaker));
    }
    if let Some(style) = style.filter(|value| !value.is_empty()) {
        cue.insert("style".to_string(), Value::String(style));
    }
    if let Some(settings) = settings.filter(|value| !value.is_empty()) {
        cue.insert("settings".to_string(), Value::Object(settings));
    }
    Value::Object(cue)
}

fn parse_srt(text: &str) -> Result<Value, String> {
    let lines = split_lines(text);
    let mut cues = Vec::new();
    let mut index = 0usize;

    while index < lines.len() {
        while index < lines.len() && lines[index].trim().is_empty() {
            index += 1;
        }
        if index >= lines.len() {
            break;
        }
        let mut block: Vec<(usize, &str)> = Vec::new();
        while index < lines.len() && !lines[index].trim().is_empty() {
            block.push((index + 1, lines[index]));
            index += 1;
        }
        if block.is_empty() {
            continue;
        }
        let (first_line_number, first_line) = block[0];
        let timing_index = if first_line.contains("-->") {
            0usize
        } else {
            let trimmed = first_line.trim();
            if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_digit()) {
                return Err(format!(
                    "SRT line {first_line_number}: expected cue index or timing line"
                ));
            }
            if block.len() < 2 || !block[1].1.contains("-->") {
                return Err(format!("SRT line {first_line_number}: missing timing line"));
            }
            1usize
        };
        let (timing_line_number, timing_line) = block[timing_index];
        let (start, end, _) = parse_timing_line(timing_line, timing_line_number, "SRT", false)?;
        let text_lines: Vec<&str> = block[timing_index + 1..]
            .iter()
            .map(|(_, line)| *line)
            .collect();
        let cue_text = join_subtitle_text(&text_lines);
        if cues.len() >= MAX_SUBTITLE_CUES {
            return Err(format!("SRT: cue count exceeds {MAX_SUBTITLE_CUES}"));
        }
        cues.push(cue_object(start, end, cue_text, None, None, None));
    }

    if cues.is_empty() {
        return Err("SRT: no cues found".to_string());
    }
    Ok(cues_object(cues))
}

fn vtt_voice_tag(tag: &str) -> Option<String> {
    let trimmed = tag.trim();
    if trimmed == "/v" {
        return Some(String::new());
    }
    let rest = trimmed.strip_prefix('v')?;
    if rest.is_empty() {
        return Some(String::new());
    }
    if let Some(after_dot) = rest.strip_prefix('.') {
        let mut parts = after_dot.splitn(2, char::is_whitespace);
        let _class = parts.next();
        return Some(parts.next().unwrap_or("").trim().to_string());
    }
    if rest.chars().next().is_some_and(char::is_whitespace) {
        return Some(rest.trim().to_string());
    }
    None
}

fn extract_vtt_voice(text: &str) -> (String, Option<String>) {
    let mut out = String::new();
    let mut speaker: Option<String> = None;
    let mut rest = text;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after = &rest[lt + 1..];
        if let Some(gt) = after.find('>') {
            let tag = &after[..gt];
            if let Some(name) = vtt_voice_tag(tag) {
                if speaker.is_none() && !name.is_empty() {
                    speaker = Some(name);
                }
                rest = &after[gt + 1..];
                continue;
            }
            out.push('<');
            rest = after;
        } else {
            out.push_str(rest);
            rest = "";
        }
    }
    out.push_str(rest);
    (out.trim().to_string(), speaker)
}

fn is_vtt_block_keyword(line: &str, keyword: &str) -> bool {
    let rest = match line.strip_prefix(keyword) {
        Some(rest) => rest,
        None => return false,
    };
    rest.is_empty() || rest.chars().next().is_some_and(char::is_whitespace)
}

fn parse_vtt(text: &str) -> Result<Value, String> {
    let lines = split_lines(text);
    let first_non_blank = lines
        .iter()
        .position(|line| !line.trim().is_empty())
        .ok_or_else(|| "WebVTT: empty input".to_string())?;
    let header = lines[first_non_blank].trim();
    let header_ok = header == "WEBVTT"
        || header
            .strip_prefix("WEBVTT")
            .is_some_and(|rest| rest.chars().next().is_some_and(char::is_whitespace));
    if !header_ok {
        return Err("WebVTT: missing WEBVTT header".to_string());
    }

    let mut cues = Vec::new();
    let mut index = first_non_blank + 1;
    let mut seen_cue = false;

    while index < lines.len() {
        while index < lines.len() && lines[index].trim().is_empty() {
            index += 1;
        }
        if index >= lines.len() {
            break;
        }
        let mut block: Vec<(usize, &str)> = Vec::new();
        while index < lines.len() && !lines[index].trim().is_empty() {
            block.push((index + 1, lines[index]));
            index += 1;
        }
        if block.is_empty() {
            continue;
        }
        let first_trimmed = block[0].1.trim_start();
        if is_vtt_block_keyword(first_trimmed, "NOTE")
            || is_vtt_block_keyword(first_trimmed, "STYLE")
            || is_vtt_block_keyword(first_trimmed, "REGION")
        {
            continue;
        }
        let timing_position = block.iter().position(|(_, line)| line.contains("-->"));
        let timing_position = match timing_position {
            Some(position) => position,
            None => {
                if !seen_cue {
                    // Header metadata (or an unknown leading block) before the first cue.
                    continue;
                }
                return Err(format!(
                    "WebVTT line {}: block has no timing line",
                    block[0].0
                ));
            }
        };
        if timing_position > 1 {
            return Err(format!(
                "WebVTT line {}: unexpected lines before timing line",
                block[timing_position].0
            ));
        }
        let (timing_line_number, timing_line) = block[timing_position];
        let (start, end, settings) =
            parse_timing_line(timing_line, timing_line_number, "WebVTT", true)?;
        let text_lines: Vec<&str> = block[timing_position + 1..]
            .iter()
            .map(|(_, line)| *line)
            .collect();
        let raw_text = join_subtitle_text(&text_lines);
        let (text, speaker) = extract_vtt_voice(&raw_text);
        if cues.len() >= MAX_SUBTITLE_CUES {
            return Err(format!("WebVTT: cue count exceeds {MAX_SUBTITLE_CUES}"));
        }
        cues.push(cue_object(start, end, text, speaker, None, settings));
        seen_cue = true;
    }

    if cues.is_empty() {
        return Err("WebVTT: no cues found".to_string());
    }
    Ok(cues_object(cues))
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len()
        && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn split_ass_fields(payload: &str, count: usize) -> Vec<&str> {
    if count == 0 {
        return Vec::new();
    }
    payload.splitn(count, ',').collect()
}

fn clean_ass_text(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '{' {
            index += 1;
            while index < chars.len() && chars[index] != '}' {
                index += 1;
            }
            if index < chars.len() {
                index += 1;
            }
            continue;
        }
        if ch == '\\' && index + 1 < chars.len() {
            match chars[index + 1] {
                'N' | 'n' => {
                    out.push('\n');
                    index += 2;
                    continue;
                }
                'h' => {
                    out.push(' ');
                    index += 2;
                    continue;
                }
                _ => {}
            }
        }
        out.push(ch);
        index += 1;
    }
    out.trim().to_string()
}

fn parse_ass(text: &str) -> Result<Value, String> {
    let lines = split_lines(text);
    let mut cues = Vec::new();
    let mut events_format: Option<Vec<String>> = None;
    let mut current_section: Option<String> = None;

    for (index, line) in lines.iter().enumerate() {
        let line_number = index + 1;
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with(';') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('[')
            && let Some(end) = rest.find(']')
        {
            let section = rest[..end].trim().to_ascii_lowercase();
            if section == "events" {
                events_format = None;
            }
            current_section = Some(section);
            continue;
        }
        let in_events = current_section.is_none() || current_section.as_deref() == Some("events");
        if !in_events {
            continue;
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Format:") {
            let fields: Vec<String> = rest
                .split(',')
                .map(|field| field.trim().to_ascii_lowercase())
                .collect();
            events_format = Some(fields);
            continue;
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Dialogue:") {
            let payload = rest.trim_start();
            let fields = match events_format.as_deref() {
                Some(format) => split_ass_fields(payload, format.len()),
                None => split_ass_fields(payload, 10),
            };
            let (start_index, end_index, style_index, name_index, text_index) =
                match events_format.as_deref() {
                    Some(format) => {
                        let find = |name: &str| format.iter().position(|field| field == name);
                        let start_index = find("start").ok_or_else(|| {
                            format!("ASS line {line_number}: Events Format missing Start")
                        })?;
                        let end_index = find("end").ok_or_else(|| {
                            format!("ASS line {line_number}: Events Format missing End")
                        })?;
                        let text_index = find("text").ok_or_else(|| {
                            format!("ASS line {line_number}: Events Format missing Text")
                        })?;
                        let style_index = find("style");
                        let name_index = find("name").or_else(|| find("actor"));
                        (start_index, end_index, style_index, name_index, text_index)
                    }
                    None => (1, 2, Some(3), Some(4), 9),
                };
            let field = |field_index: usize| -> Result<&str, String> {
                fields.get(field_index).copied().ok_or_else(|| {
                    format!("ASS line {line_number}: Dialogue line has too few fields")
                })
            };
            let start_ms = parse_timestamp_ms(field(start_index)?.trim()).map_err(|error| {
                format!("ASS line {line_number}: invalid start timestamp: {error}")
            })?;
            let end_ms = parse_timestamp_ms(field(end_index)?.trim()).map_err(|error| {
                format!("ASS line {line_number}: invalid end timestamp: {error}")
            })?;
            if end_ms < start_ms {
                return Err(format!(
                    "ASS line {line_number}: end timestamp precedes start timestamp"
                ));
            }
            let raw_text = field(text_index)?;
            let text = clean_ass_text(raw_text);
            let style = style_index
                .and_then(|style_index| fields.get(style_index))
                .map(|value| value.trim().to_string());
            let speaker = name_index
                .and_then(|name_index| fields.get(name_index))
                .map(|value| value.trim().to_string());
            if cues.len() >= MAX_SUBTITLE_CUES {
                return Err(format!("ASS: cue count exceeds {MAX_SUBTITLE_CUES}"));
            }
            cues.push(cue_object(
                format_timestamp_ms(start_ms),
                format_timestamp_ms(end_ms),
                text,
                speaker,
                style,
                None,
            ));
        }
    }

    if cues.is_empty() {
        return Err("ASS: no cues found".to_string());
    }
    Ok(cues_object(cues))
}

fn is_ass_section_header(line: &str) -> bool {
    let trimmed = line.trim();
    if !(trimmed.starts_with('[') && trimmed.ends_with(']')) {
        return false;
    }
    let section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
    matches!(
        section.as_str(),
        "script info" | "events" | "v4+ styles" | "v4 styles"
    )
}

fn detect_and_parse_subtitles(text: &str) -> Result<Value, String> {
    let lines = split_lines(text);
    let first_non_blank = lines.iter().position(|line| !line.trim().is_empty());
    if let Some(index) = first_non_blank {
        let header = lines[index].trim();
        let is_webvtt = header == "WEBVTT"
            || header
                .strip_prefix("WEBVTT")
                .is_some_and(|rest| rest.chars().next().is_some_and(char::is_whitespace));
        if is_webvtt {
            return parse_vtt(text);
        }
    }
    let has_ass_section = lines.iter().any(|line| is_ass_section_header(line));
    let has_arrow = lines.iter().any(|line| line.contains("-->"));
    let has_dialogue = lines
        .iter()
        .any(|line| strip_prefix_ignore_ascii_case(line.trim_start(), "Dialogue:").is_some());
    if has_ass_section {
        return parse_ass(text);
    }
    if has_arrow {
        return parse_srt(text);
    }
    if has_dialogue {
        return parse_ass(text);
    }
    Err("Subtitles: unrecognized format or no cues".to_string())
}

pub fn parse_subtitles(bytes: &[u8]) -> Result<Value, String> {
    let text = decode_utf8(bytes, "Subtitles")?;
    detect_and_parse_subtitles(text)
}

// ---------------------------------------------------------------------------
// Markdown
// ---------------------------------------------------------------------------

fn parse_markdown_heading(line: &str) -> Option<(u8, String)> {
    let mut spaces = 0usize;
    let mut rest = line;
    while let Some(stripped) = rest.strip_prefix(' ') {
        spaces += 1;
        if spaces > 3 {
            return None;
        }
        rest = stripped;
    }
    let hashes = rest.chars().take_while(|&c| c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let after = &rest[hashes..];
    if !after.is_empty() && !after.starts_with(' ') && !after.starts_with('\t') {
        return None;
    }
    let mut text = after.trim();
    let trimmed_end = text.trim_end();
    let trailing_hashes = trimmed_end.chars().rev().take_while(|&c| c == '#').count();
    if trailing_hashes > 0 {
        let before_hash_len = trimmed_end.len() - trailing_hashes;
        if before_hash_len == 0 {
            text = "";
        } else {
            let before = &trimmed_end[..before_hash_len];
            if before.ends_with(' ') || before.ends_with('\t') {
                text = before.trim_end();
            } else {
                text = trimmed_end;
            }
        }
    } else {
        text = trimmed_end;
    }
    Some((hashes as u8, text.trim().to_string()))
}

fn parse_markdown_fence_open(line: &str) -> Option<(char, usize, Option<String>)> {
    let mut spaces = 0usize;
    let mut rest = line;
    while let Some(stripped) = rest.strip_prefix(' ') {
        spaces += 1;
        if spaces > 3 {
            return None;
        }
        rest = stripped;
    }
    let fence_char = rest.chars().next()?;
    if fence_char != '`' && fence_char != '~' {
        return None;
    }
    let count = rest.chars().take_while(|&c| c == fence_char).count();
    if count < 3 {
        return None;
    }
    let after = &rest[count..];
    if fence_char == '`' && after.contains('`') {
        return None;
    }
    let language = after
        .split_whitespace()
        .next()
        .filter(|token| !token.is_empty())
        .map(|token| token.to_string());
    Some((fence_char, count, language))
}

fn is_markdown_fence_close(line: &str, fence_char: char, min_len: usize) -> bool {
    let mut spaces = 0usize;
    let mut rest = line;
    while let Some(stripped) = rest.strip_prefix(' ') {
        spaces += 1;
        if spaces > 3 {
            return false;
        }
        rest = stripped;
    }
    let count = rest.chars().take_while(|&c| c == fence_char).count();
    count >= min_len && rest[count..].trim().is_empty()
}

fn is_markdown_thematic_break(line: &str) -> bool {
    let leading_spaces = line.chars().take_while(|&c| c == ' ').count();
    if leading_spaces > 3 {
        return false;
    }
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in line.trim().chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if matches!(ch, '*' | '-' | '_') {
            match marker {
                None => {
                    marker = Some(ch);
                    count = 1;
                }
                Some(existing) if existing == ch => count += 1,
                _ => return false,
            }
        } else {
            return false;
        }
    }
    count >= 3
}

fn parse_markdown_quote_line(line: &str) -> Option<&str> {
    let mut spaces = 0usize;
    let mut rest = line;
    while let Some(stripped) = rest.strip_prefix(' ') {
        spaces += 1;
        if spaces > 3 {
            return None;
        }
        rest = stripped;
    }
    let after = rest.strip_prefix('>')?;
    let after = after.strip_prefix(' ').unwrap_or(after);
    Some(after.trim_end())
}

#[derive(Clone, Copy)]
struct MarkdownListMarker<'a> {
    indent: usize,
    ordered: bool,
    content: &'a str,
}

fn leading_indent(line: &str) -> (usize, &str) {
    let mut columns = 0usize;
    let mut byte_index = 0usize;
    for (index, ch) in line.char_indices() {
        match ch {
            ' ' => {
                columns += 1;
                byte_index = index + 1;
            }
            '\t' => {
                columns += 4 - (columns % 4);
                byte_index = index + 1;
            }
            _ => {
                byte_index = index;
                break;
            }
        }
    }
    (columns, &line[byte_index..])
}

fn parse_markdown_list_marker(line: &str) -> Option<MarkdownListMarker<'_>> {
    let (indent, rest) = leading_indent(line);
    let first = rest.chars().next()?;
    if matches!(first, '-' | '*' | '+') {
        let after = &rest[1..];
        if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
            return Some(MarkdownListMarker {
                indent,
                ordered: false,
                content: after.trim(),
            });
        }
        return None;
    }
    let mut digit_end = 0usize;
    let mut digit_count = 0usize;
    for (index, ch) in rest.char_indices() {
        if ch.is_ascii_digit() {
            digit_count += 1;
            digit_end = index + 1;
        } else {
            break;
        }
    }
    if digit_count == 0 || digit_count > 9 {
        return None;
    }
    let after_digits = &rest[digit_end..];
    let delimiter = after_digits.chars().next()?;
    if delimiter != '.' && delimiter != ')' {
        return None;
    }
    let after = &after_digits[1..];
    if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
        Some(MarkdownListMarker {
            indent,
            ordered: true,
            content: after.trim(),
        })
    } else {
        None
    }
}

fn append_markdown_list_continuation(item: &mut String, piece: &str) {
    let piece = piece.trim();
    if piece.is_empty() {
        return;
    }
    if !item.is_empty() {
        item.push('\n');
    }
    item.push_str(piece);
}

fn has_unescaped_pipe(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\'
            && index + 1 < chars.len()
            && (chars[index + 1] == '|' || chars[index + 1] == '\\')
        {
            index += 2;
            continue;
        }
        if ch == '|' {
            return true;
        }
        index += 1;
    }
    false
}

fn split_markdown_table_row(line: &str) -> Vec<String> {
    let mut chars: Vec<char> = line.trim().chars().collect();
    if chars.first() == Some(&'|') {
        chars.remove(0);
    }
    if chars.last() == Some(&'|') {
        let mut backslashes = 0usize;
        let mut cursor = chars.len() - 1;
        while cursor > 0 && chars[cursor - 1] == '\\' {
            backslashes += 1;
            cursor -= 1;
        }
        if backslashes.is_multiple_of(2) {
            chars.pop();
        }
    }
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\'
            && index + 1 < chars.len()
            && (chars[index + 1] == '|' || chars[index + 1] == '\\')
        {
            if chars[index + 1] == '|' {
                current.push('|');
            } else {
                current.push('\\');
            }
            index += 2;
            continue;
        }
        if ch == '|' {
            cells.push(current.trim().to_string());
            current.clear();
            index += 1;
            continue;
        }
        current.push(ch);
        index += 1;
    }
    cells.push(current.trim().to_string());
    cells
}

fn is_markdown_table_delimiter_cell(cell: &str) -> bool {
    let trimmed = cell.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut chars = trimmed.chars().peekable();
    if chars.peek() == Some(&':') {
        chars.next();
    }
    let mut hyphens = 0usize;
    while chars.peek() == Some(&'-') {
        chars.next();
        hyphens += 1;
    }
    if hyphens == 0 {
        return false;
    }
    if chars.peek() == Some(&':') {
        chars.next();
    }
    chars.next().is_none()
}

fn is_markdown_table_start(lines: &[&str], index: usize) -> bool {
    if index + 1 >= lines.len() {
        return false;
    }
    let header_line = lines[index];
    let separator_line = lines[index + 1];
    if !has_unescaped_pipe(header_line) || !has_unescaped_pipe(separator_line) {
        return false;
    }
    let header_cells = split_markdown_table_row(header_line);
    let separator_cells = split_markdown_table_row(separator_line);
    if header_cells.is_empty() || separator_cells.len() != header_cells.len() {
        return false;
    }
    separator_cells
        .iter()
        .all(|cell| is_markdown_table_delimiter_cell(cell))
}

fn parse_markdown_paragraph_line(line: &str) -> (String, bool) {
    let trailing_spaces = line.chars().rev().take_while(|&c| c == ' ').count();
    let trimmed_end = line.trim_end();
    if trailing_spaces >= 2 {
        return (trimmed_end.trim().to_string(), true);
    }
    if let Some(without) = trimmed_end.strip_suffix('\\') {
        let backslashes = trimmed_end.chars().rev().take_while(|&c| c == '\\').count();
        if backslashes % 2 == 1 {
            return (without.trim().to_string(), true);
        }
    }
    (trimmed_end.trim().to_string(), false)
}

fn is_markdown_block_start(lines: &[&str], index: usize) -> bool {
    let line = lines[index];
    if line.trim().is_empty() {
        return true;
    }
    if parse_markdown_heading(line).is_some() {
        return true;
    }
    if parse_markdown_fence_open(line).is_some() {
        return true;
    }
    if is_markdown_thematic_break(line) {
        return true;
    }
    if parse_markdown_quote_line(line).is_some() {
        return true;
    }
    if is_markdown_table_start(lines, index) {
        return true;
    }
    if parse_markdown_list_marker(line).is_some() {
        return true;
    }
    false
}

pub fn parse_markdown(bytes: &[u8]) -> Result<Value, String> {
    let text = decode_utf8(bytes, "Markdown")?;
    let lines = split_lines(text);
    if lines.len() > MAX_MARKDOWN_LINES {
        return Err(format!(
            "Markdown: input exceeds {MAX_MARKDOWN_LINES} lines"
        ));
    }

    let mut blocks: Vec<Value> = Vec::new();
    let mut start = 0usize;
    let mut front_matter: Option<String> = None;

    if !lines.is_empty()
        && lines[0].trim_end() == "---"
        && let Some(closing) = (1..lines.len()).find(|&index| {
            let candidate = lines[index].trim_end();
            candidate == "---" || candidate == "..."
        })
    {
        front_matter = Some(lines[1..closing].join("\n"));
        start = closing + 1;
    }

    let mut index = start;
    while index < lines.len() {
        if lines[index].trim().is_empty() {
            index += 1;
            continue;
        }
        if blocks.len() >= MAX_MARKDOWN_BLOCKS {
            return Err(format!(
                "Markdown: block count exceeds {MAX_MARKDOWN_BLOCKS}"
            ));
        }

        if let Some((level, heading_text)) = parse_markdown_heading(lines[index]) {
            let mut block = Map::new();
            block.insert("type".to_string(), string_value("heading"));
            block.insert("level".to_string(), Value::from(level));
            block.insert("text".to_string(), Value::String(heading_text));
            blocks.push(Value::Object(block));
            index += 1;
            continue;
        }

        if let Some((fence_char, fence_len, language)) = parse_markdown_fence_open(lines[index]) {
            let opening_line = index + 1;
            let mut body = Vec::new();
            let mut cursor = index + 1;
            let mut closed = false;
            while cursor < lines.len() {
                if is_markdown_fence_close(lines[cursor], fence_char, fence_len) {
                    closed = true;
                    break;
                }
                body.push(lines[cursor]);
                cursor += 1;
            }
            if !closed {
                return Err(format!(
                    "Markdown line {opening_line}: unclosed fenced code block"
                ));
            }
            let mut block = Map::new();
            block.insert("type".to_string(), string_value("code"));
            if let Some(language) = language {
                block.insert("language".to_string(), Value::String(language));
            }
            block.insert("text".to_string(), Value::String(body.join("\n")));
            blocks.push(Value::Object(block));
            index = cursor + 1;
            continue;
        }

        if is_markdown_thematic_break(lines[index]) {
            let mut block = Map::new();
            block.insert("type".to_string(), string_value("rule"));
            blocks.push(Value::Object(block));
            index += 1;
            continue;
        }

        if parse_markdown_quote_line(lines[index]).is_some() {
            let mut quote_lines = Vec::new();
            let mut cursor = index;
            while cursor < lines.len() {
                if let Some(content) = parse_markdown_quote_line(lines[cursor]) {
                    quote_lines.push(content);
                    cursor += 1;
                } else {
                    break;
                }
            }
            let quote_text = quote_lines.join("\n").trim().to_string();
            let mut block = Map::new();
            block.insert("type".to_string(), string_value("quote"));
            block.insert("text".to_string(), Value::String(quote_text));
            blocks.push(Value::Object(block));
            index = cursor;
            continue;
        }

        if is_markdown_table_start(&lines, index) {
            let header = split_markdown_table_row(lines[index]);
            let width = header.len();
            let header_values: Vec<Value> = header.into_iter().map(Value::String).collect();
            let mut rows = Vec::new();
            let mut cursor = index + 2;
            while cursor < lines.len() {
                let line = lines[cursor];
                if line.trim().is_empty() || !has_unescaped_pipe(line) {
                    break;
                }
                let mut cells = split_markdown_table_row(line);
                cells.resize(width, String::new());
                rows.push(Value::Array(cells.into_iter().map(Value::String).collect()));
                cursor += 1;
            }
            let mut block = Map::new();
            block.insert("type".to_string(), string_value("table"));
            block.insert("header".to_string(), Value::Array(header_values));
            block.insert("rows".to_string(), Value::Array(rows));
            blocks.push(Value::Object(block));
            index = cursor;
            continue;
        }

        if let Some(first_marker) = parse_markdown_list_marker(lines[index]) {
            let ordered = first_marker.ordered;
            let mut items: Vec<String> = vec![first_marker.content.to_string()];
            let mut current_indent = first_marker.indent;
            let mut cursor = index + 1;
            while cursor < lines.len() {
                let line = lines[cursor];
                if line.trim().is_empty() {
                    break;
                }
                if let Some(marker) = parse_markdown_list_marker(line) {
                    if marker.indent > current_indent {
                        append_markdown_list_continuation(
                            items.last_mut().expect("list always has an item"),
                            marker.content,
                        );
                        cursor += 1;
                        continue;
                    }
                    if marker.ordered == ordered {
                        items.push(marker.content.to_string());
                        current_indent = marker.indent;
                        cursor += 1;
                        continue;
                    }
                    break;
                }
                let (indent, rest) = leading_indent(line);
                if indent > current_indent {
                    append_markdown_list_continuation(
                        items.last_mut().expect("list always has an item"),
                        rest.trim(),
                    );
                    cursor += 1;
                    continue;
                }
                break;
            }
            let item_values: Vec<Value> = items
                .into_iter()
                .map(|item| Value::String(item.trim().to_string()))
                .collect();
            let mut block = Map::new();
            block.insert("type".to_string(), string_value("list"));
            block.insert("ordered".to_string(), Value::Bool(ordered));
            block.insert("items".to_string(), Value::Array(item_values));
            blocks.push(Value::Object(block));
            index = cursor;
            continue;
        }

        let mut paragraph_lines = Vec::new();
        let mut cursor = index;
        while cursor < lines.len() && !lines[cursor].trim().is_empty() {
            if cursor > index && is_markdown_block_start(&lines, cursor) {
                break;
            }
            paragraph_lines.push(parse_markdown_paragraph_line(lines[cursor]));
            cursor += 1;
        }
        let mut paragraph_text = String::new();
        for (line_index, (line_text, hard_break)) in paragraph_lines.iter().enumerate() {
            if line_index > 0 {
                let previous_hard_break = paragraph_lines[line_index - 1].1;
                if previous_hard_break {
                    paragraph_text.push('\n');
                } else {
                    paragraph_text.push(' ');
                }
            }
            let _ = hard_break;
            paragraph_text.push_str(line_text);
        }
        let mut block = Map::new();
        block.insert("type".to_string(), string_value("paragraph"));
        block.insert("text".to_string(), Value::String(paragraph_text));
        blocks.push(Value::Object(block));
        index = cursor;
    }

    let mut root = Map::new();
    root.insert("blocks".to_string(), Value::Array(blocks));
    if let Some(front_matter) = front_matter {
        root.insert("front_matter".to_string(), Value::String(front_matter));
    }
    Ok(Value::Object(root))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/text_formats.rs"]
mod tests;
