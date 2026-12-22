//! Bounded frame-level comparison for animated images (GIF, APNG, animated
//! WebP). Container frame metadata is parsed by `image_meta`; pixels are
//! decoded one frame at a time with the `image` crate so memory stays bounded
//! by a single frame per side. When a frame cannot be decoded the comparison
//! falls back to container metadata and per-frame payload digests and reports
//! `decode_mode: "metadata-only"` (or `"partial"`).

use crate::diff::image::compare_frame_buffers;
use crate::diff::image_meta::{AnimationInfo, FrameMeta, inspect_animation};
use crate::model::{AnimatedImageDiff, FieldChange, ImageFrameDiff, ImageFrameInfo};
use image::{AnimationDecoder, Frame, RgbaImage};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Cursor;

const MAX_ANIMATION_FRAMES: usize = 256;
const MAX_ANIMATION_FRAME_PIXELS: u64 = 64_000_000;
const MAX_ANIMATION_TOTAL_PIXELS: u64 = 64_000_000;

fn sha256_hex(hasher: &Sha256) -> String {
    let digest = hasher.clone().finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

fn rgba_digest(image: &RgbaImage) -> String {
    let mut hasher = Sha256::new();
    hasher.update(image.width().to_le_bytes());
    hasher.update(image.height().to_le_bytes());
    hasher.update(image.as_raw());
    sha256_hex(&hasher)
}

fn bytes_digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    sha256_hex(&hasher)
}

fn delay_ms(frame: &Frame) -> u64 {
    let (numerator, denominator) = frame.delay().numer_denom_ms();
    if denominator == 0 {
        return 0;
    }
    (u64::from(numerator) + u64::from(denominator) / 2) / u64::from(denominator)
}

fn fallback_static_info(bytes: &[u8]) -> Option<AnimationInfo> {
    let image = image::load_from_memory(bytes).ok()?;
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        return None;
    }
    Some(AnimationInfo {
        format: "still",
        width,
        height,
        frame_count: 1,
        animated: false,
        frames: vec![FrameMeta {
            width,
            height,
            offset_x: 0,
            offset_y: 0,
            duration_ms: 0,
            disposal: None,
            blend: None,
            transparent: None,
            digest: bytes_digest(bytes),
        }],
        frames_truncated: false,
    })
}

fn animation_info(bytes: &[u8]) -> Option<AnimationInfo> {
    match inspect_animation(bytes) {
        Ok(info) => Some(info),
        Err(_) => fallback_static_info(bytes),
    }
}

fn frame_iterator<'a>(
    bytes: &'a [u8],
    info: &AnimationInfo,
) -> Result<Box<dyn Iterator<Item = image::ImageResult<Frame>> + 'a>, String> {
    match info.format {
        "gif" => {
            let decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))
                .map_err(|e| e.to_string())?;
            Ok(Box::new(decoder.into_frames()))
        }
        "apng" => {
            let decoder = image::codecs::png::PngDecoder::new(Cursor::new(bytes))
                .map_err(|e| e.to_string())?;
            let animation = decoder.apng().map_err(|e| e.to_string())?;
            Ok(Box::new(animation.into_frames()))
        }
        "webp" if info.animated => {
            let decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
                .map_err(|e| e.to_string())?;
            Ok(Box::new(decoder.into_frames()))
        }
        _ => {
            let image = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
            let buffer = image.to_rgba8();
            Ok(Box::new(std::iter::once(Ok(Frame::new(buffer)))))
        }
    }
}

fn push_json_change<T: Serialize>(
    metadata: &mut Vec<FieldChange>,
    path: &str,
    left: &T,
    right: &T,
) {
    let left_value = serde_json::to_value(left).unwrap_or(Value::Null);
    let right_value = serde_json::to_value(right).unwrap_or(Value::Null);
    if left_value == right_value {
        return;
    }
    metadata.push(FieldChange {
        path: path.to_string(),
        left: Some(left_value.to_string()),
        right: Some(right_value.to_string()),
    });
}

fn compare_frame_metadata(
    metadata: &mut Vec<FieldChange>,
    left: Option<&ImageFrameInfo>,
    right: Option<&ImageFrameInfo>,
) {
    match (left, right) {
        (Some(left), Some(right)) => {
            push_json_change(metadata, "width", &left.width, &right.width);
            push_json_change(metadata, "height", &left.height, &right.height);
            push_json_change(metadata, "offset_x", &left.offset_x, &right.offset_x);
            push_json_change(metadata, "offset_y", &left.offset_y, &right.offset_y);
            push_json_change(
                metadata,
                "duration_ms",
                &left.duration_ms,
                &right.duration_ms,
            );
            push_json_change(metadata, "disposal", &left.disposal, &right.disposal);
            push_json_change(metadata, "blend", &left.blend, &right.blend);
            push_json_change(
                metadata,
                "transparent",
                &left.transparent,
                &right.transparent,
            );
            push_json_change(metadata, "digest", &left.digest, &right.digest);
        }
        (Some(_), None) => metadata.push(FieldChange {
            path: "presence".to_string(),
            left: Some("present".to_string()),
            right: None,
        }),
        (None, Some(_)) => metadata.push(FieldChange {
            path: "presence".to_string(),
            left: None,
            right: Some("present".to_string()),
        }),
        (None, None) => {}
    }
}

fn frame_info_from_meta(
    meta: Option<&FrameMeta>,
    decoded_frame: Option<&Frame>,
    decoded_digest: Option<&str>,
) -> Option<ImageFrameInfo> {
    if let Some(meta) = meta {
        return Some(ImageFrameInfo {
            width: meta.width,
            height: meta.height,
            offset_x: meta.offset_x,
            offset_y: meta.offset_y,
            duration_ms: meta.duration_ms,
            disposal: meta.disposal,
            blend: meta.blend,
            transparent: meta.transparent,
            digest: meta.digest.clone(),
            decoded_sha256: decoded_digest.map(str::to_string),
        });
    }
    let frame = decoded_frame?;
    let buffer = frame.buffer();
    Some(ImageFrameInfo {
        width: buffer.width(),
        height: buffer.height(),
        offset_x: frame.left(),
        offset_y: frame.top(),
        duration_ms: delay_ms(frame),
        disposal: None,
        blend: None,
        transparent: None,
        digest: decoded_digest.unwrap_or_default().to_string(),
        decoded_sha256: decoded_digest.map(str::to_string),
    })
}

struct DecodedFrame {
    frame: Frame,
    digest: String,
}

fn next_decoded_frame(
    iterator: &mut Option<Box<dyn Iterator<Item = image::ImageResult<Frame>> + '_>>,
    decode_error: &mut bool,
) -> Option<DecodedFrame> {
    let iterator_ref = iterator.as_mut()?;
    match iterator_ref.next() {
        Some(Ok(frame)) => {
            let pixels = u64::from(frame.buffer().width())
                .saturating_mul(u64::from(frame.buffer().height()));
            if pixels > MAX_ANIMATION_FRAME_PIXELS {
                *decode_error = true;
                *iterator = None;
                return None;
            }
            let digest = rgba_digest(frame.buffer());
            Some(DecodedFrame { frame, digest })
        }
        Some(Err(_)) => {
            *decode_error = true;
            *iterator = None;
            None
        }
        None => {
            *iterator = None;
            None
        }
    }
}

pub(crate) fn compare_animations(
    left: &[u8],
    right: &[u8],
    threshold: f64,
) -> Option<AnimatedImageDiff> {
    let left_info = animation_info(left);
    let right_info = animation_info(right);
    let left_animated = left_info.as_ref().is_some_and(|info| info.animated);
    let right_animated = right_info.as_ref().is_some_and(|info| info.animated);
    if !left_animated && !right_animated {
        return None;
    }
    let left_info = left_info?;
    let right_info = right_info?;

    let left_format = Some(left_info.format.to_string());
    let right_format = Some(right_info.format.to_string());
    let left_frame_count = left_info.frame_count;
    let right_frame_count = right_info.frame_count;
    let total_frames = left_frame_count.max(right_frame_count);
    let metadata_limit = left_info.frames.len().max(right_info.frames.len()).max(1) as u64;
    let frames_to_compare = total_frames
        .min(MAX_ANIMATION_FRAMES as u64)
        .min(metadata_limit);

    let full_canvas_pixels = u64::from(left_info.width)
        .saturating_mul(u64::from(left_info.height))
        .saturating_add(u64::from(right_info.width).saturating_mul(u64::from(right_info.height)));
    let canvas_allowed = u64::from(left_info.width).saturating_mul(u64::from(left_info.height))
        <= MAX_ANIMATION_FRAME_PIXELS
        && u64::from(right_info.width).saturating_mul(u64::from(right_info.height))
            <= MAX_ANIMATION_FRAME_PIXELS;

    let mut left_iter = if canvas_allowed {
        frame_iterator(left, &left_info).ok()
    } else {
        None
    };
    let mut right_iter = if canvas_allowed {
        frame_iterator(right, &right_info).ok()
    } else {
        None
    };
    let mut decode_error = false;
    let mut pixel_budget_exhausted = !canvas_allowed;
    let mut pixel_budget = MAX_ANIMATION_TOTAL_PIXELS;
    let mut frames = Vec::with_capacity(frames_to_compare as usize);
    let mut frames_changed = 0usize;
    let mut total_differing_pixels = 0u64;
    let mut total_pixels = 0u64;

    for index in 0..frames_to_compare as usize {
        let left_meta = left_info.frames.get(index);
        let right_meta = right_info.frames.get(index);
        let mut left_decoded: Option<DecodedFrame> = None;
        let mut right_decoded: Option<DecodedFrame> = None;

        if !pixel_budget_exhausted && (left_iter.is_some() || right_iter.is_some()) {
            if full_canvas_pixels > pixel_budget {
                pixel_budget_exhausted = true;
                left_iter = None;
                right_iter = None;
            } else {
                pixel_budget = pixel_budget.saturating_sub(full_canvas_pixels);
                left_decoded = next_decoded_frame(&mut left_iter, &mut decode_error);
                right_decoded = next_decoded_frame(&mut right_iter, &mut decode_error);
            }
        }

        let left_info = frame_info_from_meta(
            left_meta,
            left_decoded.as_ref().map(|decoded| &decoded.frame),
            left_decoded.as_ref().map(|decoded| decoded.digest.as_str()),
        );
        let right_info = frame_info_from_meta(
            right_meta,
            right_decoded.as_ref().map(|decoded| &decoded.frame),
            right_decoded
                .as_ref()
                .map(|decoded| decoded.digest.as_str()),
        );

        let mut metadata = Vec::new();
        compare_frame_metadata(&mut metadata, left_info.as_ref(), right_info.as_ref());

        let mut differing_pixels = None;
        let mut frame_total_pixels = None;
        let mut diff_ratio = None;
        let mut max_channel_delta = None;

        match (&left_decoded, &right_decoded) {
            (Some(left_frame), Some(right_frame)) => {
                let stats = compare_frame_buffers(
                    left_frame.frame.buffer(),
                    right_frame.frame.buffer(),
                    threshold,
                );
                differing_pixels = Some(stats.differing_pixels);
                frame_total_pixels = Some(stats.total_pixels);
                max_channel_delta = Some(stats.max_channel_delta);
                diff_ratio = Some(if stats.total_pixels == 0 {
                    0.0
                } else {
                    stats.differing_pixels as f64 / stats.total_pixels as f64
                });
                total_differing_pixels =
                    total_differing_pixels.saturating_add(stats.differing_pixels);
                total_pixels = total_pixels.saturating_add(stats.total_pixels);
            }
            (Some(frame), None) if right_info.is_none() => {
                let pixels = u64::from(frame.frame.buffer().width())
                    .saturating_mul(u64::from(frame.frame.buffer().height()));
                differing_pixels = Some(pixels);
                frame_total_pixels = Some(pixels);
                diff_ratio = Some(if pixels == 0 { 0.0 } else { 1.0 });
                max_channel_delta = Some(255);
                total_differing_pixels = total_differing_pixels.saturating_add(pixels);
                total_pixels = total_pixels.saturating_add(pixels);
            }
            (None, Some(frame)) if left_info.is_none() => {
                let pixels = u64::from(frame.frame.buffer().width())
                    .saturating_mul(u64::from(frame.frame.buffer().height()));
                differing_pixels = Some(pixels);
                frame_total_pixels = Some(pixels);
                diff_ratio = Some(if pixels == 0 { 0.0 } else { 1.0 });
                max_channel_delta = Some(255);
                total_differing_pixels = total_differing_pixels.saturating_add(pixels);
                total_pixels = total_pixels.saturating_add(pixels);
            }
            _ => {}
        }

        let changed = !metadata.is_empty()
            || differing_pixels.is_some_and(|count| count > 0)
            || left_info.is_some() != right_info.is_some();
        if changed {
            frames_changed += 1;
        }
        frames.push(ImageFrameDiff {
            index,
            changed,
            left: left_info,
            right: right_info,
            differing_pixels,
            total_pixels: frame_total_pixels,
            diff_ratio,
            max_channel_delta,
            metadata,
        });
    }

    let presented_frames = frames
        .iter()
        .filter(|frame| frame.left.is_some() || frame.right.is_some())
        .count();
    let fully_decoded_frames = frames
        .iter()
        .filter(|frame| {
            let left_ok = frame
                .left
                .as_ref()
                .is_none_or(|info| info.decoded_sha256.is_some());
            let right_ok = frame
                .right
                .as_ref()
                .is_none_or(|info| info.decoded_sha256.is_some());
            (frame.left.is_some() || frame.right.is_some()) && left_ok && right_ok
        })
        .count();
    let decode_mode = if fully_decoded_frames == 0 {
        "metadata-only"
    } else if decode_error || fully_decoded_frames < presented_frames {
        "partial"
    } else {
        "decoded"
    };
    let truncated = total_frames > frames_to_compare
        || left_info.frames_truncated
        || right_info.frames_truncated
        || pixel_budget_exhausted;
    let changed_ratio = if total_pixels == 0 {
        0.0
    } else {
        total_differing_pixels as f64 / total_pixels as f64
    };

    Some(AnimatedImageDiff {
        left_format,
        right_format,
        left_frame_count,
        right_frame_count,
        frames_compared: frames.len(),
        frames_changed,
        total_differing_pixels,
        total_pixels,
        changed_ratio,
        decode_mode: decode_mode.to_string(),
        truncated,
        frames,
    })
}

pub(crate) fn animation_has_differences(diff: &AnimatedImageDiff) -> bool {
    diff.frames_changed > 0
        || diff.left_frame_count != diff.right_frame_count
        || diff.left_format != diff.right_format
}

#[cfg(test)]
#[path = "../../tests/unit/diff/image_animation.rs"]
mod tests;
