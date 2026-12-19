use crate::model::WaveformDiff;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, Track, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;

const MAX_WINDOWS: usize = 1024;
const MAX_PACKETS: usize = 200_000;
const WINDOW_MS: u32 = 100;
const WINDOW_CHANGE_THRESHOLD: f32 = 0.01;

#[derive(Debug)]
pub struct Waveform {
    pub sample_rate: u32,
    pub channels: usize,
    pub windows: Vec<f32>,
    pub truncated: bool,
}

struct WaveformAccumulator {
    sample_rate: u32,
    channels: usize,
    window_frames: usize,
    frames: usize,
    total_frames: u64,
    sum_squares: f64,
    windows: Vec<f32>,
    truncated: bool,
}

impl WaveformAccumulator {
    fn new(sample_rate: u32, channels: usize) -> Self {
        let window_frames =
            ((u64::from(sample_rate) * u64::from(WINDOW_MS) + 500) / 1000).max(1) as usize;
        Self {
            sample_rate,
            channels,
            window_frames,
            frames: 0,
            total_frames: 0,
            sum_squares: 0.0,
            windows: Vec::new(),
            truncated: false,
        }
    }

    fn current_rms(&self) -> f32 {
        if self.frames == 0 {
            return 0.0;
        }
        let rms = (self.sum_squares / self.frames as f64).sqrt() as f32;
        if rms.is_finite() { rms } else { 0.0 }
    }

    fn push_samples(&mut self, samples: &[f32]) {
        if self.truncated || self.channels == 0 {
            return;
        }
        for frame in samples.chunks_exact(self.channels) {
            if self.windows.len() >= MAX_WINDOWS {
                self.truncated = true;
                return;
            }
            let energy: f64 = frame
                .iter()
                .map(|sample| {
                    let value = f64::from(*sample);
                    if value.is_finite() {
                        value * value
                    } else {
                        0.0
                    }
                })
                .sum();
            self.sum_squares += energy / self.channels as f64;
            self.frames += 1;
            self.total_frames += 1;
            if self.frames >= self.window_frames {
                let rms = self.current_rms();
                self.windows.push(rms);
                self.frames = 0;
                self.sum_squares = 0.0;
            }
        }
    }

    fn finish(mut self) -> Waveform {
        if self.frames > 0 {
            if self.windows.len() >= MAX_WINDOWS {
                self.truncated = true;
            } else {
                let rms = self.current_rms();
                self.windows.push(rms);
            }
        }
        Waveform {
            sample_rate: self.sample_rate,
            channels: self.channels,
            windows: self.windows,
            truncated: self.truncated,
        }
    }
}

enum PacketStep {
    Packet(Packet),
    End,
    UnexpectedEof,
}

fn next_packet(format: &mut dyn FormatReader) -> Result<PacketStep, String> {
    match format.next_packet() {
        Ok(Some(packet)) => Ok(PacketStep::Packet(packet)),
        Ok(None) => Ok(PacketStep::End),
        Err(SymphoniaError::IoError(error))
            if error.kind() == std::io::ErrorKind::UnexpectedEof =>
        {
            Ok(PacketStep::UnexpectedEof)
        }
        Err(error) => Err(format!("media packet: {error}")),
    }
}

fn select_audio_track(format: &dyn FormatReader) -> Option<Track> {
    format.default_track(TrackType::Audio).cloned().or_else(|| {
        format
            .tracks()
            .iter()
            .find(|track| {
                track
                    .codec_params
                    .as_ref()
                    .is_some_and(|params| params.audio().is_some())
            })
            .cloned()
    })
}

struct TrackAccumulator {
    hasher: Sha256,
    packets: u64,
    bytes: u64,
    first_pts: Option<i64>,
    last_pts: Option<i64>,
}

impl TrackAccumulator {
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
            packets: 0,
            bytes: 0,
            first_pts: None,
            last_pts: None,
        }
    }

    fn record(&mut self, pts: i64, data: &[u8]) {
        // Prefix each packet with its length so that repacketized streams cannot
        // collide by concatenating to the same byte sequence.
        self.hasher.update((data.len() as u64).to_le_bytes());
        self.hasher.update(data);
        self.packets += 1;
        self.bytes += data.len() as u64;
        self.first_pts = Some(self.first_pts.map_or(pts, |current| current.min(pts)));
        self.last_pts = Some(self.last_pts.map_or(pts, |current| current.max(pts)));
    }

    fn digest(&self) -> String {
        hex(&self.hasher.clone().finalize())
    }
}

impl Default for TrackAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

pub fn audio_waveform(path: &Path) -> Result<Waveform, String> {
    let mut format = open_format(path)?;
    let track =
        select_audio_track(format.as_ref()).ok_or_else(|| "media: no audio track".to_string())?;
    let expected_frames = track.num_frames;
    let params = track
        .codec_params
        .clone()
        .ok_or_else(|| "media: audio track has no codec parameters".to_string())?;
    let audio_params = params
        .audio()
        .ok_or_else(|| "media: track is not audio".to_string())?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(audio_params, &AudioDecoderOptions::default())
        .map_err(|error| format!("media decoder: {error}"))?;
    let mut accumulator = None;
    let mut samples = Vec::new();
    let mut packets = 0usize;
    let mut packet_cap_hit = false;
    let mut decode_failed = false;
    let mut unexpected_eof = false;
    loop {
        let packet = match next_packet(format.as_mut())? {
            PacketStep::Packet(packet) => packet,
            PacketStep::End => break,
            PacketStep::UnexpectedEof => {
                unexpected_eof = true;
                break;
            }
        };
        if packet.track_id != track.id {
            continue;
        }
        packets += 1;
        if packets > MAX_PACKETS {
            packet_cap_hit = true;
            break;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let accumulator = accumulator.get_or_insert_with(|| {
                    WaveformAccumulator::new(
                        decoded.spec().rate(),
                        decoded.spec().channels().count(),
                    )
                });
                samples.clear();
                decoded.copy_to_vec_interleaved(&mut samples);
                accumulator.push_samples(&samples);
                if accumulator.truncated {
                    break;
                }
            }
            Err(_) => decode_failed = true,
        }
    }
    let Some(accumulator) = accumulator else {
        return Err("media: audio track decoded no frames".to_string());
    };
    let short_eof = unexpected_eof
        && expected_frames.is_some_and(|expected| accumulator.total_frames < expected);
    let mut waveform = accumulator.finish();
    waveform.truncated |= packet_cap_hit || decode_failed || short_eof;
    Ok(waveform)
}

pub fn waveform_diff(left: Waveform, right: Waveform) -> WaveformDiff {
    let windows = left.windows.len().max(right.windows.len());
    let mut max_delta = 0.0f32;
    let mut changed_windows = 0usize;
    for index in 0..windows {
        let left_value = left.windows.get(index).copied().unwrap_or(0.0);
        let right_value = right.windows.get(index).copied().unwrap_or(0.0);
        let delta = (left_value - right_value).abs();
        max_delta = max_delta.max(delta);
        if delta > WINDOW_CHANGE_THRESHOLD {
            changed_windows += 1;
        }
    }
    WaveformDiff {
        sample_rate: left.sample_rate,
        channels: left.channels,
        window_ms: WINDOW_MS,
        left: left.windows,
        right: right.windows,
        max_delta,
        changed_windows,
        truncated: left.truncated || right.truncated,
    }
}

fn open_format(path: &Path) -> Result<Box<dyn FormatReader>, String> {
    let file = std::fs::File::open(path).map_err(|error| format!("media open: {error}"))?;
    let stream = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|value| value.to_str()) {
        hint.with_extension(extension);
    }
    symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|error| format!("media probe: {error}"))
}

pub fn video_value(path: &Path) -> Result<Value, String> {
    let mut format = open_format(path)?;
    let container = format.format_info().short_name.to_string();
    let media_info = format!("{:?}", format.media_info());
    let tracks: Vec<Value> = format
        .tracks()
        .iter()
        .map(|track| {
            let params = track.codec_params.as_ref();
            let (kind, codec, sample_rate, channels, width, height) = match params {
                Some(params) => match params {
                    symphonia::core::codecs::CodecParameters::Audio(audio) => (
                        "audio",
                        format!("{:?}", audio.codec),
                        audio.sample_rate,
                        audio.channels.as_ref().map(|channels| channels.count()),
                        None,
                        None,
                    ),
                    symphonia::core::codecs::CodecParameters::Video(video) => (
                        "video",
                        format!("{:?}", video.codec),
                        None,
                        None,
                        video.width,
                        video.height,
                    ),
                    symphonia::core::codecs::CodecParameters::Subtitle(subtitle) => (
                        "subtitle",
                        format!("{:?}", subtitle.codec),
                        None,
                        None,
                        None,
                        None,
                    ),
                    _ => ("unknown", String::new(), None, None, None, None),
                },
                None => ("unknown", String::new(), None, None, None, None),
            };
            json!({
                "id": track.id,
                "kind": kind,
                "codec": codec,
                "language": track.language,
                "sample_rate": sample_rate,
                "channels": channels,
                "width": width,
                "height": height,
                "num_frames": track.num_frames,
                "start_ts": track.start_ts.get(),
                "duration": format!("{:?}", track.duration),
                "time_base": format!("{:?}", track.time_base),
            })
        })
        .collect();
    let audio_track = select_audio_track(format.as_ref());
    let mut decoder: Option<Box<dyn AudioDecoder>> = audio_track.as_ref().and_then(|track| {
        track
            .codec_params
            .as_ref()
            .and_then(|params| params.audio())
            .and_then(|audio| {
                symphonia::default::get_codecs()
                    .make_audio_decoder(audio, &AudioDecoderOptions::default())
                    .ok()
            })
    });
    let mut waveform: Option<WaveformAccumulator> = None;
    let mut track_stats_acc: BTreeMap<u32, TrackAccumulator> = BTreeMap::new();
    let mut samples = Vec::new();
    let mut packet_total = 0usize;
    let mut packet_truncated = false;
    let mut audio_decode_failed = false;
    loop {
        let packet = match next_packet(format.as_mut())? {
            PacketStep::Packet(packet) => packet,
            PacketStep::End => break,
            PacketStep::UnexpectedEof => {
                packet_truncated = true;
                break;
            }
        };
        packet_total += 1;
        if packet_total > MAX_PACKETS {
            packet_truncated = true;
            break;
        }
        track_stats_acc
            .entry(packet.track_id)
            .or_default()
            .record(packet.pts.get(), &packet.data);
        if !waveform
            .as_ref()
            .is_some_and(|accumulator| accumulator.truncated)
            && let Some(audio_track) = &audio_track
            && packet.track_id == audio_track.id
            && let Some(decoder) = decoder.as_mut()
        {
            match decoder.decode(&packet) {
                Ok(decoded) => {
                    let accumulator = waveform.get_or_insert_with(|| {
                        WaveformAccumulator::new(
                            decoded.spec().rate(),
                            decoded.spec().channels().count(),
                        )
                    });
                    samples.clear();
                    decoded.copy_to_vec_interleaved(&mut samples);
                    accumulator.push_samples(&samples);
                }
                Err(_) => audio_decode_failed = true,
            }
        }
    }
    if packet_total == 0 {
        return Err("media: container has no packets".to_string());
    }
    let track_stats: Vec<Value> = format
        .tracks()
        .iter()
        .map(|track| match track_stats_acc.get(&track.id) {
            Some(stats) => json!({
                "id": track.id,
                "packets": stats.packets,
                "bytes": stats.bytes,
                "first_pts": stats.first_pts,
                "last_pts": stats.last_pts,
                "packet_sha256": stats.digest(),
            }),
            None => json!({
                "id": track.id,
                "packets": 0,
                "bytes": 0,
                "first_pts": null,
                "last_pts": null,
                "packet_sha256": null,
            }),
        })
        .collect();
    let waveform = waveform.map(|accumulator| {
        let mut waveform = accumulator.finish();
        waveform.truncated |= audio_decode_failed || packet_truncated;
        json!({
            "sample_rate": waveform.sample_rate,
            "channels": waveform.channels,
            "window_ms": WINDOW_MS,
            "rms": waveform.windows,
            "truncated": waveform.truncated,
        })
    });
    Ok(json!({
        "format": "video",
        "container": container,
        "media_info": media_info,
        "tracks": tracks,
        "track_stats": track_stats,
        "audio_waveform": waveform,
        "packets_truncated": packet_truncated,
    }))
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[cfg(test)]
#[path = "../../tests/unit/diff/media.rs"]
mod tests;
