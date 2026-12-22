//! Pure-Rust Standard MIDI File (SMF) parser.
//!
//! Supports formats 0, 1 and 2, ticks-per-quarter and SMPTE divisions, running status, channel
//! voice messages, system-exclusive events and meta events. Output is deterministic JSON:
//!
//! ```json
//! {
//!   "format": 1,
//!   "track_count": 2,
//!   "division": 480,
//!   "ticks_per_quarter": 480,
//!   "tracks": [{
//!     "index": 0,
//!     "name": null,
//!     "events_count": 4,
//!     "note_count": 2,
//!     "note_on_count": 1,
//!     "note_off_count": 1,
//!     "note_min_pitch": 60,
//!     "note_max_pitch": 60,
//!     "channels": [0],
//!     "programs": [5],
//!     "tempo_changes": [],
//!     "time_signatures": [],
//!     "key_signatures": [],
//!     "smpte_offsets": [],
//!     "texts": [],
//!     "controllers_count": 0,
//!     "sysex_count": 0,
//!     "sequence_number": null,
//!     "event_sha256": "..."
//!   }]
//! }
//! ```
//!
//! `note_on_count` counts note-on events with non-zero velocity, `note_off_count` counts note-off
//! events plus note-on events with zero velocity, and `note_count` is the total of both.
//! `channels` is sorted ascending and unique; `programs` is unique in first-seen order.
//! `event_sha256` hashes a canonical normalized event stream (delta time, normalized status/kind
//! and payload bytes) so any change to notes, velocities, controllers, timing or meta data changes
//! the digest. Running status is expanded in the canonical stream.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const MAX_TRACKS: usize = 256;
const MAX_TOTAL_EVENTS: usize = 2_000_000;

/// Parse a Standard MIDI File from raw bytes into deterministic JSON.
pub fn parse_midi(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 8 {
        return Err("truncated MIDI header (expected 'MThd' chunk)".to_string());
    }
    if &bytes[0..4] != b"MThd" {
        return Err("invalid MIDI header signature (expected 'MThd')".to_string());
    }
    let header_len = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if header_len < 6 {
        return Err(format!(
            "invalid SMF header length {header_len} (must be at least 6)"
        ));
    }
    let header_end = 8usize
        .checked_add(header_len)
        .ok_or_else(|| "SMF header length overflow".to_string())?;
    if header_end > bytes.len() {
        return Err(format!(
            "truncated SMF header chunk (declared {header_len} bytes, {} available)",
            bytes.len().saturating_sub(8)
        ));
    }

    let format = u16::from_be_bytes([bytes[8], bytes[9]]);
    let ntrks = u16::from_be_bytes([bytes[10], bytes[11]]);
    let division = u16::from_be_bytes([bytes[12], bytes[13]]);

    if format > 2 {
        return Err(format!(
            "unsupported SMF format {format} (expected 0, 1 or 2)"
        ));
    }
    if ntrks == 0 {
        return Err("SMF declares zero tracks".to_string());
    }
    let declared_tracks = usize::from(ntrks);
    if declared_tracks > MAX_TRACKS {
        return Err(format!(
            "SMF declares too many tracks ({declared_tracks}, limit {MAX_TRACKS})"
        ));
    }
    if format == 0 && ntrks != 1 {
        return Err(format!(
            "format 0 SMF must declare exactly one track (found {ntrks})"
        ));
    }

    let ticks_per_quarter = validate_division(division)?;

    let mut pos = header_end;
    let mut tracks: Vec<Value> = Vec::with_capacity(declared_tracks);
    let mut total_events = 0usize;

    while pos < bytes.len() {
        if bytes.len() - pos < 8 {
            return Err(format!("truncated MIDI chunk header at offset {pos}"));
        }
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_len = u32::from_be_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        let data_end = pos
            .checked_add(chunk_len)
            .ok_or_else(|| "MIDI chunk length overflow".to_string())?;
        if data_end > bytes.len() {
            return Err(format!(
                "truncated MIDI chunk {:?} (declared {chunk_len} bytes, {} available)",
                String::from_utf8_lossy(chunk_id),
                bytes.len().saturating_sub(pos)
            ));
        }
        let data = &bytes[pos..data_end];
        if chunk_id == b"MTrk" {
            if tracks.len() >= MAX_TRACKS {
                return Err(format!("too many MIDI tracks (limit {MAX_TRACKS})"));
            }
            let index = tracks.len();
            let track = parse_track(data, index, &mut total_events)?;
            tracks.push(track);
        }
        // Unknown chunk types are skipped safely using their declared bounds-checked length.
        pos = data_end;
    }

    if tracks.len() != declared_tracks {
        return Err(format!(
            "MIDI track count mismatch: header declares {declared_tracks}, found {}",
            tracks.len()
        ));
    }

    Ok(json!({
        "format": format,
        "track_count": ntrks,
        "division": division,
        "ticks_per_quarter": ticks_per_quarter,
        "tracks": tracks,
    }))
}

fn validate_division(division: u16) -> Result<Option<u16>, String> {
    if division & 0x8000 != 0 {
        let fps = (division >> 8) as u8 as i8;
        let ticks_per_frame = (division & 0x00FF) as u8;
        if !matches!(fps, -24 | -25 | -29 | -30) {
            return Err(format!(
                "invalid SMPTE division: unsupported frame rate {fps}"
            ));
        }
        if ticks_per_frame == 0 {
            return Err("invalid SMPTE division: ticks per frame is zero".to_string());
        }
        Ok(None)
    } else {
        if division == 0 {
            return Err("invalid division: ticks per quarter is zero".to_string());
        }
        Ok(Some(division))
    }
}

fn read_vlq(data: &[u8], pos: &mut usize) -> Result<u32, String> {
    let mut value: u32 = 0;
    for _ in 0..4 {
        if *pos >= data.len() {
            return Err("truncated variable-length quantity".to_string());
        }
        let byte = data[*pos];
        *pos += 1;
        value = (value << 7) | u32::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err("malformed variable-length quantity (more than 4 bytes)".to_string())
}

fn decode_text(data: &[u8]) -> String {
    match std::str::from_utf8(data) {
        Ok(text) => text.to_string(),
        Err(_) => data.iter().map(|byte| char::from(*byte)).collect(),
    }
}

fn text_kind(meta_type: u8) -> &'static str {
    match meta_type {
        0x01 => "text",
        0x02 => "copyright",
        0x03 => "track_name",
        0x04 => "instrument",
        0x05 => "lyric",
        0x06 => "marker",
        0x07 => "cue",
        _ => "text",
    }
}

fn require_meta_len(
    track: usize,
    meta_type: u8,
    payload: &[u8],
    expected: usize,
) -> Result<(), String> {
    if payload.len() != expected {
        return Err(format!(
            "track {track}: meta event 0x{meta_type:02X} expects {expected} data bytes, found {}",
            payload.len()
        ));
    }
    Ok(())
}

fn push_channel_event(canonical: &mut Vec<u8>, delta: u32, status: u8, data: &[u8]) {
    canonical.extend_from_slice(&delta.to_be_bytes());
    canonical.push(0x01);
    canonical.push(status);
    canonical.push(data.len() as u8);
    canonical.extend_from_slice(data);
}

fn push_sysex_event(canonical: &mut Vec<u8>, delta: u32, status: u8, payload: &[u8]) {
    canonical.extend_from_slice(&delta.to_be_bytes());
    canonical.push(0x02);
    canonical.push(status);
    canonical.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    canonical.extend_from_slice(payload);
}

fn push_meta_event(canonical: &mut Vec<u8>, delta: u32, meta_type: u8, payload: &[u8]) {
    canonical.extend_from_slice(&delta.to_be_bytes());
    canonical.push(0x03);
    canonical.push(meta_type);
    canonical.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    canonical.extend_from_slice(payload);
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn parse_track(data: &[u8], index: usize, total_events: &mut usize) -> Result<Value, String> {
    let mut pos = 0usize;
    let mut tick: u64 = 0;
    let mut running_status: Option<u8> = None;
    let mut saw_eot = false;
    let mut canonical: Vec<u8> = Vec::new();
    let mut events_count = 0usize;

    let mut channels: BTreeSet<u8> = BTreeSet::new();
    let mut programs: Vec<u8> = Vec::new();
    let mut program_seen: BTreeSet<u8> = BTreeSet::new();
    let mut note_count = 0usize;
    let mut note_on_count = 0usize;
    let mut note_off_count = 0usize;
    let mut note_min_pitch: Option<u8> = None;
    let mut note_max_pitch: Option<u8> = None;
    let mut controllers_count = 0usize;
    let mut sysex_count = 0usize;
    let mut tempo_changes: Vec<Value> = Vec::new();
    let mut time_signatures: Vec<Value> = Vec::new();
    let mut key_signatures: Vec<Value> = Vec::new();
    let mut smpte_offsets: Vec<Value> = Vec::new();
    let mut texts: Vec<Value> = Vec::new();
    let mut name: Option<String> = None;
    let mut sequence_number: Option<u16> = None;

    while pos < data.len() {
        let delta = read_vlq(data, &mut pos).map_err(|err| format!("track {index}: {err}"))?;
        tick = tick
            .checked_add(u64::from(delta))
            .ok_or_else(|| format!("track {index}: tick counter overflow"))?;
        if pos >= data.len() {
            return Err(format!("track {index}: truncated event after delta time"));
        }
        *total_events += 1;
        if *total_events > MAX_TOTAL_EVENTS {
            return Err(format!(
                "MIDI event limit exceeded (limit {MAX_TOTAL_EVENTS})"
            ));
        }

        let first = data[pos];
        if first >= 0x80 {
            pos += 1;
            if first == 0xFF {
                running_status = None;
                if pos >= data.len() {
                    return Err(format!("track {index}: truncated meta event type"));
                }
                let meta_type = data[pos];
                pos += 1;
                let len = read_vlq(data, &mut pos)
                    .map_err(|err| format!("track {index}: meta event length: {err}"))?
                    as usize;
                let end = pos
                    .checked_add(len)
                    .ok_or_else(|| format!("track {index}: meta event length overflow"))?;
                if end > data.len() {
                    return Err(format!(
                        "track {index}: truncated meta event 0x{meta_type:02X} (declared {len} bytes)"
                    ));
                }
                let payload = &data[pos..end];
                pos = end;

                if meta_type == 0x2F {
                    if !payload.is_empty() {
                        return Err(format!(
                            "track {index}: end-of-track meta event must have zero length"
                        ));
                    }
                    if pos != data.len() {
                        return Err(format!(
                            "track {index}: unexpected data after end-of-track event"
                        ));
                    }
                    push_meta_event(&mut canonical, delta, meta_type, payload);
                    events_count += 1;
                    saw_eot = true;
                    break;
                }

                push_meta_event(&mut canonical, delta, meta_type, payload);
                events_count += 1;

                match meta_type {
                    0x00 => {
                        require_meta_len(index, meta_type, payload, 2)?;
                        sequence_number = Some(u16::from_be_bytes([payload[0], payload[1]]));
                    }
                    0x01..=0x07 => {
                        let text = decode_text(payload);
                        if meta_type == 0x03 {
                            name = Some(text.clone());
                        }
                        texts.push(json!({
                            "tick": tick,
                            "type": meta_type,
                            "kind": text_kind(meta_type),
                            "text": text,
                        }));
                    }
                    0x20 | 0x21 => {
                        require_meta_len(index, meta_type, payload, 1)?;
                    }
                    0x51 => {
                        require_meta_len(index, meta_type, payload, 3)?;
                        let microseconds = (u32::from(payload[0]) << 16)
                            | (u32::from(payload[1]) << 8)
                            | u32::from(payload[2]);
                        tempo_changes.push(json!({
                            "tick": tick,
                            "microseconds_per_quarter": microseconds,
                        }));
                    }
                    0x54 => {
                        require_meta_len(index, meta_type, payload, 5)?;
                        let rate_code = (payload[0] >> 5) & 0x03;
                        let frame_rate = match rate_code {
                            0 => 24,
                            1 => 25,
                            2 => 29,
                            _ => 30,
                        };
                        smpte_offsets.push(json!({
                            "tick": tick,
                            "frame_rate": frame_rate,
                            "hours": payload[0] & 0x1F,
                            "minutes": payload[1],
                            "seconds": payload[2],
                            "frames": payload[3],
                            "subframes": payload[4],
                        }));
                    }
                    0x58 => {
                        require_meta_len(index, meta_type, payload, 4)?;
                        let denominator_power = payload[1];
                        if denominator_power > 30 {
                            return Err(format!(
                                "track {index}: time signature denominator exponent {denominator_power} is too large"
                            ));
                        }
                        time_signatures.push(json!({
                            "tick": tick,
                            "numerator": payload[0],
                            "denominator": 1u32 << denominator_power,
                            "clocks_per_click": payload[2],
                            "thirty_seconds_per_quarter": payload[3],
                        }));
                    }
                    0x59 => {
                        require_meta_len(index, meta_type, payload, 2)?;
                        if payload[1] > 1 {
                            return Err(format!(
                                "track {index}: invalid key signature mode {}",
                                payload[1]
                            ));
                        }
                        key_signatures.push(json!({
                            "tick": tick,
                            "sharps_flats": i32::from(payload[0] as i8),
                            "minor": payload[1] == 1,
                        }));
                    }
                    _ => {
                        // Unknown meta events are skipped safely; their bytes are in the digest.
                    }
                }
                continue;
            }

            if first == 0xF0 || first == 0xF7 {
                running_status = None;
                let len = read_vlq(data, &mut pos)
                    .map_err(|err| format!("track {index}: sysex length: {err}"))?
                    as usize;
                let end = pos
                    .checked_add(len)
                    .ok_or_else(|| format!("track {index}: sysex length overflow"))?;
                if end > data.len() {
                    return Err(format!(
                        "track {index}: truncated sysex event (declared {len} bytes)"
                    ));
                }
                let payload = &data[pos..end];
                pos = end;
                push_sysex_event(&mut canonical, delta, first, payload);
                sysex_count += 1;
                events_count += 1;
                continue;
            }

            if first < 0xF0 {
                running_status = Some(first);
            } else {
                return Err(format!(
                    "track {index}: unsupported system status byte 0x{first:02X}"
                ));
            }
        }

        let status = if first >= 0x80 {
            first
        } else {
            match running_status {
                Some(status) => status,
                None => {
                    return Err(format!(
                        "track {index}: running status used without a prior channel status"
                    ));
                }
            }
        };
        let high = status >> 4;
        let channel = status & 0x0F;
        let data_len = match high {
            0x8 | 0x9 | 0xA | 0xB | 0xE => 2usize,
            0xC | 0xD => 1usize,
            _ => {
                return Err(format!(
                    "track {index}: invalid channel message status 0x{status:02X}"
                ));
            }
        };
        let mut message = [0u8; 2];
        for slot in &mut message[..data_len] {
            if pos >= data.len() {
                return Err(format!(
                    "track {index}: truncated channel message (status 0x{status:02X})"
                ));
            }
            let byte = data[pos];
            if byte & 0x80 != 0 {
                return Err(format!(
                    "track {index}: unexpected status byte 0x{byte:02X} inside channel message data"
                ));
            }
            *slot = byte;
            pos += 1;
        }

        push_channel_event(&mut canonical, delta, status, &message[..data_len]);
        events_count += 1;
        channels.insert(channel);

        match high {
            0x8 => {
                note_off_count += 1;
                note_count += 1;
            }
            0x9 => {
                let pitch = message[0];
                let velocity = message[1];
                if velocity > 0 {
                    note_on_count += 1;
                    note_count += 1;
                    note_min_pitch =
                        Some(note_min_pitch.map_or(pitch, |current| current.min(pitch)));
                    note_max_pitch =
                        Some(note_max_pitch.map_or(pitch, |current| current.max(pitch)));
                } else {
                    note_off_count += 1;
                    note_count += 1;
                }
            }
            0xA => {}
            0xB => {
                controllers_count += 1;
            }
            0xC => {
                let program = message[0];
                if program_seen.insert(program) {
                    programs.push(program);
                }
            }
            0xD | 0xE => {}
            _ => {}
        }
    }

    if !saw_eot {
        return Err(format!("track {index}: missing end-of-track meta event"));
    }

    let channels: Vec<u8> = channels.into_iter().collect();
    let event_sha256 = hex_digest(&canonical);

    Ok(json!({
        "index": index,
        "name": name,
        "events_count": events_count,
        "note_count": note_count,
        "note_on_count": note_on_count,
        "note_off_count": note_off_count,
        "note_min_pitch": note_min_pitch,
        "note_max_pitch": note_max_pitch,
        "channels": channels,
        "programs": programs,
        "tempo_changes": tempo_changes,
        "time_signatures": time_signatures,
        "key_signatures": key_signatures,
        "smpte_offsets": smpte_offsets,
        "texts": texts,
        "controllers_count": controllers_count,
        "sysex_count": sysex_count,
        "sequence_number": sequence_number,
        "event_sha256": event_sha256,
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/midi.rs"]
mod tests;
