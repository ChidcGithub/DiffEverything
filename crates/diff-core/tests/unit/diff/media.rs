//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use tempfile::tempdir;

fn pcm16_wav(sample_rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let bits_per_sample = 16u16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&byte_rate.to_le_bytes());
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn write_file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn waveform(windows: Vec<f32>) -> Waveform {
    Waveform {
        sample_rate: 8_000,
        channels: 1,
        windows,
        truncated: false,
    }
}

#[test]
fn audio_waveform_normalizes_and_averages_channels() {
    let dir = tempdir().unwrap();
    let mut samples = Vec::new();
    for _ in 0..1_600 {
        samples.push(16_384i16);
        samples.push(0i16);
    }
    let path = write_file(&dir, "stereo.wav", &pcm16_wav(8_000, 2, &samples));
    let waveform = audio_waveform(&path).unwrap();
    assert_eq!(waveform.sample_rate, 8_000);
    assert_eq!(waveform.channels, 2);
    assert_eq!(waveform.windows.len(), 2);
    assert!(!waveform.truncated);
    for window in &waveform.windows {
        assert!(
            (window - 0.353_553).abs() < 0.005,
            "expected normalized channel RMS, got {window}"
        );
    }
}

#[test]
fn audio_waveform_rounds_window_frames_and_supports_low_sample_rates() {
    let dir = tempdir().unwrap();
    let low_rate = write_file(&dir, "low-rate.wav", &pcm16_wav(800, 1, &[16_384; 160]));
    let low = audio_waveform(&low_rate).unwrap();
    assert_eq!(low.windows.len(), 2);
    assert!(!low.truncated);

    let fractional = write_file(
        &dir,
        "fractional.wav",
        &pcm16_wav(11_025, 1, &[16_384; 11_025]),
    );
    let fractional = audio_waveform(&fractional).unwrap();
    assert_eq!(fractional.windows.len(), 10);
    assert!(!fractional.truncated);
}

#[test]
fn audio_waveform_keeps_full_resolution_past_256_windows() {
    let dir = tempdir().unwrap();
    let frames = 8_000 * 30;
    let path = write_file(&dir, "long.wav", &pcm16_wav(8_000, 1, &vec![8_192; frames]));
    let waveform = audio_waveform(&path).unwrap();
    assert_eq!(waveform.windows.len(), 300);
    assert!(!waveform.truncated);
    assert!((waveform.windows[0] - 0.25).abs() < 0.005);
}

#[test]
fn waveform_accumulator_marks_truncation_only_when_frames_are_dropped() {
    let mut exact = WaveformAccumulator::new(1_000, 1);
    exact.push_samples(&vec![0.5; 100 * MAX_WINDOWS]);
    assert_eq!(exact.windows.len(), MAX_WINDOWS);
    assert!(!exact.truncated);
    let waveform = exact.finish();
    assert_eq!(waveform.windows.len(), MAX_WINDOWS);
    assert!(!waveform.truncated);

    let mut overflow = WaveformAccumulator::new(1_000, 1);
    overflow.push_samples(&vec![0.5; 100 * MAX_WINDOWS + 1]);
    assert_eq!(overflow.windows.len(), MAX_WINDOWS);
    assert!(overflow.truncated);
    let waveform = overflow.finish();
    assert_eq!(waveform.windows.len(), MAX_WINDOWS);
    assert!(waveform.truncated);
}

#[test]
fn waveform_accumulator_sanitizes_non_finite_samples() {
    let mut accumulator = WaveformAccumulator::new(1_000, 1);
    accumulator.push_samples(&[f32::NAN, 0.5, f32::INFINITY]);
    let waveform = accumulator.finish();
    assert_eq!(waveform.windows.len(), 1);
    let expected = (0.25f32 / 3.0).sqrt();
    assert!(waveform.windows[0].is_finite());
    assert!((waveform.windows[0] - expected).abs() < 1e-6);
}

#[test]
fn waveform_diff_counts_extra_windows_as_silence() {
    let diff = waveform_diff(waveform(vec![0.2, 0.4]), waveform(vec![0.2, 0.4, 0.6, 0.8]));
    assert_eq!(diff.changed_windows, 2);
    assert!((diff.max_delta - 0.8).abs() < 1e-6);
    assert_eq!(diff.left.len(), 2);
    assert_eq!(diff.right.len(), 4);
    assert!(!diff.truncated);

    let silent_tail = waveform_diff(waveform(vec![0.2, 0.4]), waveform(vec![0.2, 0.4, 0.0]));
    assert_eq!(silent_tail.changed_windows, 0);
    assert_eq!(silent_tail.max_delta, 0.0);
}

#[test]
fn track_accumulator_frames_packets_and_pts_bounds() {
    let mut stats = TrackAccumulator::new();
    stats.record(100, b"ab");
    stats.record(40, b"c");
    stats.record(80, b"");
    assert_eq!(stats.packets, 3);
    assert_eq!(stats.bytes, 3);
    assert_eq!(stats.first_pts, Some(40));
    assert_eq!(stats.last_pts, Some(100));

    let mut repacketized = TrackAccumulator::new();
    repacketized.record(40, b"a");
    repacketized.record(80, b"bc");
    repacketized.record(100, b"");
    assert_eq!(repacketized.packets, stats.packets);
    assert_eq!(repacketized.bytes, stats.bytes);
    assert_ne!(
        stats.digest(),
        repacketized.digest(),
        "packet boundaries must affect the digest"
    );

    let mut copy = TrackAccumulator::new();
    copy.record(100, b"ab");
    copy.record(40, b"c");
    copy.record(80, b"");
    assert_eq!(stats.digest(), copy.digest());
}

#[test]
fn video_value_reports_deterministic_track_stats_and_waveform() {
    let dir = tempdir().unwrap();
    let path = write_file(&dir, "tone.wav", &pcm16_wav(8_000, 1, &[16_384; 8_000]));
    let value = video_value(&path).unwrap();
    assert_eq!(value["format"], "video");
    assert_eq!(value["container"], "wave");
    assert_eq!(value["tracks"][0]["kind"], "audio");
    assert_eq!(value["tracks"][0]["sample_rate"], 8_000);
    assert_eq!(value["tracks"][0]["channels"], 1);
    assert_eq!(value["tracks"][0]["num_frames"], 8_000);
    assert!(value["track_stats"][0]["packets"].as_u64().unwrap() > 0);
    assert_eq!(value["track_stats"][0]["bytes"], 16_000);
    assert_eq!(value["track_stats"][0]["first_pts"], 0);
    assert!(value["track_stats"][0]["last_pts"].as_i64().unwrap() > 0);
    let hash = value["track_stats"][0]["packet_sha256"]
        .as_str()
        .expect("packet hash");
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(value["packets_truncated"], false);

    let waveform = &value["audio_waveform"];
    assert_eq!(waveform["sample_rate"], 8_000);
    assert_eq!(waveform["channels"], 1);
    assert_eq!(waveform["window_ms"], 100);
    assert_eq!(waveform["truncated"], false);
    assert_eq!(waveform["rms"].as_array().unwrap().len(), 10);

    assert_eq!(value, video_value(&path).unwrap());
}

#[test]
fn truncated_media_marks_waveform_and_video_truncation() {
    let dir = tempdir().unwrap();
    let mut bytes = pcm16_wav(8_000, 1, &[16_384; 8_000]);
    bytes.truncate(44 + 4_000);
    let path = write_file(&dir, "truncated.wav", &bytes);

    let waveform = audio_waveform(&path).unwrap();
    assert!(waveform.truncated);
    assert!(!waveform.windows.is_empty());

    let value = video_value(&path).unwrap();
    assert_eq!(value["packets_truncated"], true);
    assert_eq!(value["audio_waveform"]["truncated"], true);
    assert!(value["track_stats"][0]["packets"].as_u64().unwrap() > 0);
}

#[test]
fn empty_and_invalid_media_report_actionable_errors() {
    let dir = tempdir().unwrap();
    let empty = write_file(&dir, "empty.wav", &pcm16_wav(8_000, 1, &[]));
    assert!(audio_waveform(&empty).is_err());
    let error = video_value(&empty).unwrap_err();
    assert!(error.contains("no packets"), "{error}");

    let invalid = write_file(&dir, "invalid.wav", b"not a media file");
    let error = audio_waveform(&invalid).unwrap_err();
    assert!(error.starts_with("media probe:"), "{error}");
}
