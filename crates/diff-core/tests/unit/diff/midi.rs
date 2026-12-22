//! Unit tests for the Standard MIDI File parser, compiled as a child of `diff::midi`.
use super::*;
use serde_json::{Value, json};

fn vlq(mut value: u32) -> Vec<u8> {
    let mut buf = vec![(value & 0x7F) as u8];
    value >>= 7;
    while value > 0 {
        buf.push(((value & 0x7F) as u8) | 0x80);
        value >>= 7;
    }
    buf.reverse();
    buf
}

fn events(items: &[(u32, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (delta, bytes) in items {
        out.extend_from_slice(&vlq(*delta));
        out.extend_from_slice(bytes);
    }
    out
}

fn append_event(out: &mut Vec<u8>, delta: u32, bytes: &[u8]) {
    out.extend_from_slice(&vlq(delta));
    out.extend_from_slice(bytes);
}

fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(id);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

fn mtrk(body: &[u8]) -> Vec<u8> {
    chunk(b"MTrk", body)
}

fn header(format: u16, ntrks: u16, division: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"MThd");
    out.extend_from_slice(&6u32.to_be_bytes());
    out.extend_from_slice(&format.to_be_bytes());
    out.extend_from_slice(&ntrks.to_be_bytes());
    out.extend_from_slice(&division.to_be_bytes());
    out
}

fn file(format: u16, division: u16, track_bodies: &[Vec<u8>]) -> Vec<u8> {
    let mut out = header(format, track_bodies.len() as u16, division);
    for body in track_bodies {
        out.extend_from_slice(&mtrk(body));
    }
    out
}

fn eot_body() -> Vec<u8> {
    events(&[(0, b"\xFF\x2F\x00")])
}

fn full_featured_format0() -> Vec<u8> {
    let body = events(&[
        (0, b"\xFF\x03\x05Piano"),
        (0, b"\xFF\x58\x04\x04\x02\x18\x08"),
        (0, b"\xFF\x59\x02\x02\x01"),
        (0, b"\xFF\x51\x03\x07\xA1\x20"),
        (0, b"\xC0\x05"),
        (0, b"\x90\x3C\x64"),
        (240, b"\x40\x50"),
        (480, b"\x80\x3C\x40"),
        (0, b"\x40\x40"),
        (0, b"\xB0\x07\x64"),
        (0, b"\xF0\x03\x7E\x7F\xF7"),
        (0, b"\xFF\x2F\x00"),
    ]);
    file(0, 480, &[body])
}

#[test]
fn parses_format0_track_with_tempo_notes_running_status_and_meta() {
    let doc = parse_midi(&full_featured_format0()).unwrap();
    assert_eq!(doc["format"], json!(0));
    assert_eq!(doc["track_count"], json!(1));
    assert_eq!(doc["division"], json!(480));
    assert_eq!(doc["ticks_per_quarter"], json!(480));

    let tracks = doc["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), 1);
    let track = &tracks[0];
    assert_eq!(track["index"], json!(0));
    assert_eq!(track["name"], json!("Piano"));
    assert_eq!(track["events_count"], json!(12));
    assert_eq!(track["note_count"], json!(4));
    assert_eq!(track["note_on_count"], json!(2));
    assert_eq!(track["note_off_count"], json!(2));
    assert_eq!(track["note_min_pitch"], json!(60));
    assert_eq!(track["note_max_pitch"], json!(64));
    assert_eq!(track["channels"], json!([0]));
    assert_eq!(track["programs"], json!([5]));
    assert_eq!(
        track["tempo_changes"],
        json!([{"tick": 0, "microseconds_per_quarter": 500000}])
    );
    assert_eq!(
        track["time_signatures"],
        json!([{
            "tick": 0,
            "numerator": 4,
            "denominator": 4,
            "clocks_per_click": 24,
            "thirty_seconds_per_quarter": 8
        }])
    );
    assert_eq!(
        track["key_signatures"],
        json!([{"tick": 0, "sharps_flats": 2, "minor": true}])
    );
    assert_eq!(
        track["texts"],
        json!([{"tick": 0, "type": 3, "kind": "track_name", "text": "Piano"}])
    );
    assert_eq!(track["controllers_count"], json!(1));
    assert_eq!(track["sysex_count"], json!(1));
    assert_eq!(track["sequence_number"], Value::Null);
    assert_eq!(track["event_sha256"].as_str().unwrap().len(), 64);
}

#[test]
fn parses_format1_multitrack() {
    let tempo_track = events(&[
        (0, b"\xFF\x51\x03\x0F\x42\x40"),
        (0, b"\xFF\x58\x04\x03\x02\x18\x08"),
        (0, b"\xFF\x2F\x00"),
    ]);
    let voice_track = events(&[
        (0, b"\xFF\x03\x04Lead"),
        (0, b"\xC1\x10"),
        (0, b"\x91\x3C\x7F"),
        (0, b"\xE1\x00\x40"),
        (0, b"\xA1\x3C\x20"),
        (0, b"\xD1\x30"),
        (480, b"\xFF\x51\x03\x07\xA1\x20"),
        (0, b"\x81\x3C\x00"),
        (0, b"\xFF\x2F\x00"),
    ]);
    let doc = parse_midi(&file(1, 96, &[tempo_track, voice_track])).unwrap();
    assert_eq!(doc["format"], json!(1));
    assert_eq!(doc["track_count"], json!(2));
    assert_eq!(doc["division"], json!(96));
    assert_eq!(doc["ticks_per_quarter"], json!(96));

    let t0 = &doc["tracks"][0];
    assert_eq!(t0["index"], json!(0));
    assert_eq!(t0["name"], Value::Null);
    assert_eq!(t0["events_count"], json!(3));
    assert_eq!(t0["note_count"], json!(0));
    assert_eq!(t0["note_min_pitch"], Value::Null);
    assert_eq!(t0["channels"], json!([]));
    assert_eq!(t0["programs"], json!([]));
    assert_eq!(
        t0["tempo_changes"],
        json!([{"tick": 0, "microseconds_per_quarter": 1000000}])
    );
    assert_eq!(t0["time_signatures"][0]["numerator"], json!(3));
    assert_eq!(t0["time_signatures"][0]["denominator"], json!(4));

    let t1 = &doc["tracks"][1];
    assert_eq!(t1["index"], json!(1));
    assert_eq!(t1["name"], json!("Lead"));
    assert_eq!(t1["events_count"], json!(9));
    assert_eq!(t1["note_count"], json!(2));
    assert_eq!(t1["note_on_count"], json!(1));
    assert_eq!(t1["note_off_count"], json!(1));
    assert_eq!(t1["note_min_pitch"], json!(60));
    assert_eq!(t1["note_max_pitch"], json!(60));
    assert_eq!(t1["channels"], json!([1]));
    assert_eq!(t1["programs"], json!([16]));
    assert_eq!(
        t1["tempo_changes"],
        json!([{"tick": 480, "microseconds_per_quarter": 500000}])
    );
}

#[test]
fn parses_text_meta_events_sequence_number_and_smpte_offset() {
    let body = events(&[
        (0, b"\xFF\x00\x02\x00\x07"),
        (0, b"\xFF\x54\x05\x41\x02\x03\x04\x05"),
        (0, b"\xFF\x01\x01A"),
        (0, b"\xFF\x02\x01B"),
        (0, b"\xFF\x03\x01C"),
        (0, b"\xFF\x04\x01D"),
        (0, b"\xFF\x05\x01E"),
        (0, b"\xFF\x06\x01F"),
        (0, b"\xFF\x07\x01G"),
        (0, b"\xFF\x20\x01\x00"),
        (0, b"\xFF\x21\x01\x02"),
        (0, b"\xFF\x7F\x02\x12\x34"),
        (0, b"\xFF\x2F\x00"),
    ]);
    let doc = parse_midi(&file(0, 480, &[body])).unwrap();
    let track = &doc["tracks"][0];
    assert_eq!(track["sequence_number"], json!(7));
    assert_eq!(track["name"], json!("C"));
    assert_eq!(track["events_count"], json!(13));
    let texts = track["texts"].as_array().unwrap();
    assert_eq!(texts.len(), 7);
    for (index, text) in texts.iter().enumerate() {
        assert_eq!(text["type"], json!(index as u8 + 1));
    }
    assert_eq!(texts[0]["kind"], json!("text"));
    assert_eq!(texts[1]["kind"], json!("copyright"));
    assert_eq!(texts[2]["kind"], json!("track_name"));
    assert_eq!(texts[3]["kind"], json!("instrument"));
    assert_eq!(texts[4]["kind"], json!("lyric"));
    assert_eq!(texts[5]["kind"], json!("marker"));
    assert_eq!(texts[6]["kind"], json!("cue"));
    assert_eq!(texts[6]["text"], json!("G"));
    assert_eq!(
        track["smpte_offsets"],
        json!([{
            "tick": 0,
            "frame_rate": 29,
            "hours": 1,
            "minutes": 2,
            "seconds": 3,
            "frames": 4,
            "subframes": 5
        }])
    );
}

#[test]
fn parses_smpte_division() {
    let smpte_division = 0xE728u16; // -25 fps, 40 ticks per frame
    let doc = parse_midi(&file(0, smpte_division, &[eot_body()])).unwrap();
    assert_eq!(doc["division"], json!(smpte_division));
    assert_eq!(doc["ticks_per_quarter"], Value::Null);
}

#[test]
fn programs_are_unique_in_first_seen_order() {
    let body = events(&[
        (0, b"\xC0\x05"),
        (0, b"\xC0\x05"),
        (0, b"\xC0\x7F"),
        (0, b"\xC1\x05"),
        (0, b"\xFF\x2F\x00"),
    ]);
    let doc = parse_midi(&file(0, 480, &[body])).unwrap();
    let track = &doc["tracks"][0];
    assert_eq!(track["programs"], json!([5, 127]));
    assert_eq!(track["channels"], json!([0, 1]));
    assert_eq!(track["events_count"], json!(5));
}

#[test]
fn digest_changes_with_velocity_pitch_timing_and_controllers() {
    let build = |note: u8, velocity: u8, delta: u32, controller: u8| {
        let mut body = Vec::new();
        append_event(&mut body, 0, &[0x90, note, velocity]);
        append_event(&mut body, 0, &[0xB0, 0x07, controller]);
        append_event(&mut body, delta, &[0x80, note, 0x40]);
        append_event(&mut body, 0, &[0xFF, 0x2F, 0x00]);
        parse_midi(&file(0, 480, &[body])).unwrap()
    };
    let base = build(60, 100, 480, 64);
    let base_digest = base["tracks"][0]["event_sha256"].clone();

    let velocity = build(60, 101, 480, 64);
    assert_ne!(velocity["tracks"][0]["event_sha256"], base_digest);

    let pitch = build(61, 100, 480, 64);
    assert_ne!(pitch["tracks"][0]["event_sha256"], base_digest);
    assert_eq!(pitch["tracks"][0]["note_min_pitch"], json!(61));

    let timing = build(60, 100, 481, 64);
    assert_ne!(timing["tracks"][0]["event_sha256"], base_digest);

    let controller = build(60, 100, 480, 65);
    assert_ne!(controller["tracks"][0]["event_sha256"], base_digest);

    // Running status is normalized: explicit and running-status streams hash identically.
    let mut running = Vec::new();
    append_event(&mut running, 0, &[0x90, 0x3C, 0x64]);
    append_event(&mut running, 10, &[0x40, 0x50]);
    append_event(&mut running, 0, &[0xFF, 0x2F, 0x00]);
    let mut explicit = Vec::new();
    append_event(&mut explicit, 0, &[0x90, 0x3C, 0x64]);
    append_event(&mut explicit, 10, &[0x90, 0x40, 0x50]);
    append_event(&mut explicit, 0, &[0xFF, 0x2F, 0x00]);
    let both = parse_midi(&file(1, 480, &[running, explicit])).unwrap();
    assert_eq!(
        both["tracks"][0]["event_sha256"],
        both["tracks"][1]["event_sha256"]
    );
}

#[test]
fn skips_unknown_chunks_and_extra_header_bytes() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"MThd");
    bytes.extend_from_slice(&8u32.to_be_bytes());
    bytes.extend_from_slice(&0u16.to_be_bytes());
    bytes.extend_from_slice(&1u16.to_be_bytes());
    bytes.extend_from_slice(&480u16.to_be_bytes());
    bytes.extend_from_slice(&[0xAA, 0xBB]);
    bytes.extend_from_slice(b"XFIH");
    bytes.extend_from_slice(&3u32.to_be_bytes());
    bytes.extend_from_slice(&[1, 2, 3]);
    bytes.extend_from_slice(&mtrk(&eot_body()));
    let doc = parse_midi(&bytes).unwrap();
    assert_eq!(doc["format"], json!(0));
    assert_eq!(doc["track_count"], json!(1));
    assert_eq!(doc["division"], json!(480));
    assert_eq!(doc["tracks"][0]["events_count"], json!(1));
}

#[test]
fn rejects_malformed_and_truncated_files() {
    assert!(parse_midi(&[]).is_err());
    assert!(parse_midi(b"MThd").is_err());
    assert!(parse_midi(b"RIFF\x00\x00\x00\x06").is_err());

    // Header length < 6 and truncated header payload.
    assert!(parse_midi(b"MThd\x00\x00\x00\x05\x00\x00\x00\x00\x00\x00").is_err());
    assert!(parse_midi(b"MThd\x00\x00\x00\x06\x00\x01").is_err());

    // Unsupported format, zero tracks, too many tracks, format 0 with multiple tracks.
    assert!(parse_midi(&file(3, 480, &[eot_body()])).is_err());
    let mut zero_tracks = header(1, 0, 480);
    zero_tracks.extend_from_slice(&mtrk(&eot_body()));
    assert!(parse_midi(&zero_tracks).is_err());
    let too_many = header(1, 257, 480);
    assert!(parse_midi(&too_many).is_err());
    let mut format0_two = header(0, 2, 480);
    format0_two.extend_from_slice(&mtrk(&eot_body()));
    format0_two.extend_from_slice(&mtrk(&eot_body()));
    assert!(parse_midi(&format0_two).is_err());

    // Track count mismatches (too few and too many MTrk chunks).
    let mut too_few = header(1, 2, 480);
    too_few.extend_from_slice(&mtrk(&eot_body()));
    assert!(parse_midi(&too_few).is_err());
    let mut too_many_tracks = header(1, 1, 480);
    too_many_tracks.extend_from_slice(&mtrk(&eot_body()));
    too_many_tracks.extend_from_slice(&mtrk(&eot_body()));
    assert!(parse_midi(&too_many_tracks).is_err());

    // Truncated chunk header and chunk payload.
    let mut short_chunk_header = header(0, 1, 480);
    short_chunk_header.extend_from_slice(b"MTrk\x00\x00");
    assert!(parse_midi(&short_chunk_header).is_err());
    let mut short_chunk_data = header(0, 1, 480);
    short_chunk_data.extend_from_slice(b"MTrk");
    short_chunk_data.extend_from_slice(&100u32.to_be_bytes());
    short_chunk_data.extend_from_slice(&[0, 0xFF, 0x2F]);
    assert!(parse_midi(&short_chunk_data).is_err());

    // Invalid division values.
    assert!(parse_midi(&file(0, 0, &[eot_body()])).is_err());
    assert!(parse_midi(&file(0, 0x8028, &[eot_body()])).is_err());
    assert!(parse_midi(&file(0, 0xE700, &[eot_body()])).is_err());

    // Track-level malformed streams.
    let bad_bodies: Vec<Vec<u8>> = vec![
        // Truncated channel message.
        events(&[(0, b"\x90\x3C")]),
        // Missing end-of-track.
        events(&[(0, b"\x90\x3C\x64")]),
        // Data after end-of-track.
        events(&[(0, b"\xFF\x2F\x00"), (0, b"\x90\x3C\x64")]),
        // VLQ longer than 4 bytes.
        vec![0x81, 0x80, 0x80, 0x80, 0x00],
        // Running status without prior channel status.
        events(&[(0, b"\x3C\x40")]),
        // Status byte inside channel data bytes.
        events(&[(0, b"\x90\x3C\x80")]),
        // Unsupported system status.
        events(&[(0, b"\xF1\x00\x00")]),
        // Truncated meta payload.
        events(&[(0, b"\xFF\x51\x03\x07\xA1")]),
        // Wrong fixed length for tempo meta event.
        events(&[(0, b"\xFF\x51\x02\x07\xA1"), (0, b"\xFF\x2F\x00")]),
        // Non-zero end-of-track length.
        events(&[(0, b"\xFF\x2F\x01\x00")]),
        // Invalid key signature mode.
        events(&[(0, b"\xFF\x59\x02\x00\x02"), (0, b"\xFF\x2F\x00")]),
        // Invalid time signature denominator exponent.
        events(&[(0, b"\xFF\x58\x04\x04\x1F\x18\x08"), (0, b"\xFF\x2F\x00")]),
        // Truncated sysex payload.
        events(&[(0, b"\xF0\x05\x01\x02")]),
        // Missing event bytes after delta time.
        vec![0x00],
        // Running status is cleared by a meta event.
        events(&[
            (0, b"\x90\x3C\x64"),
            (0, b"\xFF\x01\x00"),
            (10, b"\x3C\x00"),
        ]),
    ];
    for (index, bad) in bad_bodies.into_iter().enumerate() {
        let bytes = file(0, 480, &[bad]);
        let result = parse_midi(&bytes);
        assert!(result.is_err(), "malformed track case {index} should fail");
    }
}
