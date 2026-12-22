//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use image::{Delay, Rgba, RgbaImage};
use std::io::Write as _;

fn solid(width: u32, height: u32, color: [u8; 4]) -> RgbaImage {
    RgbaImage::from_pixel(width, height, Rgba(color))
}

fn encode_gif(frames: &[(RgbaImage, u64)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(std::io::Cursor::new(&mut bytes));
        encoder
            .set_repeat(image::codecs::gif::Repeat::Infinite)
            .unwrap();
        for (image, delay_ms) in frames {
            let frame = image::Frame::from_parts(
                image.clone(),
                0,
                0,
                Delay::from_numer_denom_ms(*delay_ms as u32, 1),
            );
            encoder.encode_frame(frame).unwrap();
        }
    }
    bytes
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    out
}

fn zlib_scanlines(image: &RgbaImage) -> Vec<u8> {
    let mut raw = Vec::new();
    for row in image.rows() {
        raw.push(0u8);
        for pixel in row {
            raw.extend_from_slice(&pixel.0);
        }
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&raw).unwrap();
    encoder.finish().unwrap()
}

struct ApngFrame {
    image: RgbaImage,
    delay_num: u16,
    delay_den: u16,
    dispose: u8,
    blend: u8,
}

fn encode_apng(frames: &[ApngFrame]) -> Vec<u8> {
    let width = frames[0].image.width();
    let height = frames[0].image.height();
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
    let mut actl = Vec::new();
    actl.extend_from_slice(&(frames.len() as u32).to_be_bytes());
    actl.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&png_chunk(b"acTL", &actl));
    let mut sequence = 0u32;
    for (index, frame) in frames.iter().enumerate() {
        let mut fctl = Vec::new();
        fctl.extend_from_slice(&sequence.to_be_bytes());
        sequence += 1;
        fctl.extend_from_slice(&frame.image.width().to_be_bytes());
        fctl.extend_from_slice(&frame.image.height().to_be_bytes());
        fctl.extend_from_slice(&0u32.to_be_bytes());
        fctl.extend_from_slice(&0u32.to_be_bytes());
        fctl.extend_from_slice(&frame.delay_num.to_be_bytes());
        fctl.extend_from_slice(&frame.delay_den.to_be_bytes());
        fctl.push(frame.dispose);
        fctl.push(frame.blend);
        out.extend_from_slice(&png_chunk(b"fcTL", &fctl));
        let compressed = zlib_scanlines(&frame.image);
        if index == 0 {
            out.extend_from_slice(&png_chunk(b"IDAT", &compressed));
        } else {
            let mut fdat = Vec::new();
            fdat.extend_from_slice(&sequence.to_be_bytes());
            sequence += 1;
            fdat.extend_from_slice(&compressed);
            out.extend_from_slice(&png_chunk(b"fdAT", &fdat));
        }
    }
    out.extend_from_slice(&png_chunk(b"IEND", &[]));
    out
}

fn webp_chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

fn animated_webp_metadata(durations: &[u32]) -> Vec<u8> {
    let mut chunks = Vec::new();
    let flags = 0x02u8;
    let mut vp8x = vec![flags, 0, 0, 0];
    vp8x.extend_from_slice(&[9, 0, 0, 0, 0, 0, 19, 0, 0]);
    chunks.push(webp_chunk(b"VP8X", &vp8x));
    chunks.push(webp_chunk(b"ANIM", &[0u8; 4]));
    for duration in durations {
        let mut anmf = vec![0u8; 16];
        anmf[12] = (*duration & 0xff) as u8;
        anmf[13] = ((*duration >> 8) & 0xff) as u8;
        anmf[14] = ((*duration >> 16) & 0xff) as u8;
        chunks.push(webp_chunk(b"ANMF", &anmf));
    }
    let mut payload = b"WEBP".to_vec();
    for chunk in chunks {
        payload.extend_from_slice(&chunk);
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

#[test]
fn identical_animated_gif_decodes_frames_without_differences() {
    let frames = vec![
        (solid(2, 2, [255, 0, 0, 255]), 100),
        (solid(2, 2, [0, 0, 255, 255]), 200),
    ];
    let bytes = encode_gif(&frames);
    let animation = compare_animations(&bytes, &bytes, 0.0).expect("animated diff");
    assert_eq!(animation.left_frame_count, 2);
    assert_eq!(animation.right_frame_count, 2);
    assert_eq!(animation.frames_compared, 2);
    assert_eq!(animation.frames_changed, 0);
    assert_eq!(animation.decode_mode, "decoded");
    assert!(!animation.truncated);
    assert_eq!(animation.total_differing_pixels, 0);
    assert_eq!(animation.total_pixels, 8);
    assert_eq!(animation.left_format.as_deref(), Some("gif"));
    assert_eq!(animation.frames[0].left.as_ref().unwrap().duration_ms, 100);
    assert_eq!(animation.frames[1].left.as_ref().unwrap().duration_ms, 200);
    assert_eq!(animation.frames[0].left.as_ref().unwrap().width, 2);
    assert!(!animation_has_differences(&animation));
}

#[test]
fn animated_gif_detects_second_frame_pixel_and_timing_changes() {
    let left_frames = vec![
        (solid(2, 2, [255, 0, 0, 255]), 100),
        (solid(2, 2, [0, 255, 0, 255]), 100),
    ];
    let right_frames = vec![
        (solid(2, 2, [255, 0, 0, 255]), 100),
        (solid(2, 2, [0, 0, 255, 255]), 300),
    ];
    let left = encode_gif(&left_frames);
    let right = encode_gif(&right_frames);
    let animation = compare_animations(&left, &right, 0.0).expect("animated diff");
    assert_eq!(animation.frames_compared, 2);
    assert_eq!(animation.frames_changed, 1);
    assert_eq!(animation.decode_mode, "decoded");
    assert!(!animation.frames[0].changed);
    assert!(animation.frames[1].changed);
    assert_eq!(animation.frames[0].differing_pixels, Some(0));
    let second = &animation.frames[1];
    assert_eq!(second.differing_pixels, Some(4));
    assert_eq!(second.total_pixels, Some(4));
    assert_eq!(second.diff_ratio, Some(1.0));
    assert_eq!(second.max_channel_delta, Some(255));
    let duration = second
        .metadata
        .iter()
        .find(|field| field.path == "duration_ms")
        .expect("duration metadata change");
    assert_eq!(duration.left.as_deref(), Some("100"));
    assert_eq!(duration.right.as_deref(), Some("300"));
    assert!(animation_has_differences(&animation));
}

#[test]
fn animated_frame_count_difference_reports_one_sided_frame() {
    let two_frames = encode_gif(&[
        (solid(2, 2, [255, 255, 0, 255]), 100),
        (solid(2, 2, [0, 255, 255, 255]), 100),
    ]);
    let one_frame = encode_gif(&[(solid(2, 2, [255, 255, 0, 255]), 100)]);
    let animation = compare_animations(&two_frames, &one_frame, 0.0).expect("animated diff");
    assert_eq!(animation.left_frame_count, 2);
    assert_eq!(animation.right_frame_count, 1);
    assert_eq!(animation.frames_compared, 2);
    assert_eq!(animation.frames_changed, 1);
    let second = &animation.frames[1];
    assert!(second.left.is_some());
    assert!(second.right.is_none());
    assert_eq!(second.differing_pixels, Some(4));
    assert!(second.metadata.iter().any(|field| field.path == "presence"));
}

#[test]
fn apng_frame_metadata_disposal_and_pixels_are_compared() {
    let red = solid(2, 2, [255, 0, 0, 255]);
    let blue = solid(2, 2, [0, 0, 255, 255]);
    let left = encode_apng(&[
        ApngFrame {
            image: red.clone(),
            delay_num: 1,
            delay_den: 10,
            dispose: 0,
            blend: 0,
        },
        ApngFrame {
            image: blue.clone(),
            delay_num: 2,
            delay_den: 10,
            dispose: 0,
            blend: 0,
        },
    ]);
    let right = encode_apng(&[
        ApngFrame {
            image: red,
            delay_num: 1,
            delay_den: 10,
            dispose: 1,
            blend: 0,
        },
        ApngFrame {
            image: solid(2, 2, [0, 255, 0, 255]),
            delay_num: 2,
            delay_den: 10,
            dispose: 0,
            blend: 1,
        },
    ]);
    let animation = compare_animations(&left, &right, 0.0).expect("apng diff");
    assert_eq!(animation.left_format.as_deref(), Some("apng"));
    assert_eq!(animation.decode_mode, "decoded");
    assert_eq!(animation.frames_compared, 2);
    assert_eq!(animation.frames_changed, 2);
    assert_eq!(animation.frames[0].differing_pixels, Some(0));
    assert!(
        animation.frames[0]
            .metadata
            .iter()
            .any(|field| field.path == "disposal")
    );
    assert_eq!(animation.frames[1].differing_pixels, Some(4));
    assert!(
        animation.frames[1]
            .metadata
            .iter()
            .any(|field| field.path == "blend")
    );
    assert_eq!(animation.frames[0].left.as_ref().unwrap().duration_ms, 100);
    assert_eq!(animation.frames[1].right.as_ref().unwrap().duration_ms, 200);
}

#[test]
fn animated_webp_without_pixel_decoder_falls_back_to_metadata_and_digests() {
    let left = animated_webp_metadata(&[100, 200]);
    let right = animated_webp_metadata(&[100, 350]);
    let animation = compare_animations(&left, &right, 0.0).expect("webp diff");
    assert_eq!(animation.left_format.as_deref(), Some("webp"));
    assert_eq!(animation.left_frame_count, 2);
    assert_eq!(animation.frames_compared, 2);
    assert_eq!(animation.decode_mode, "metadata-only");
    assert!(!animation.truncated);
    assert_eq!(animation.frames_changed, 1);
    let second = &animation.frames[1];
    assert_eq!(second.left.as_ref().unwrap().duration_ms, 200);
    assert_eq!(second.right.as_ref().unwrap().duration_ms, 350);
    assert!(second.differing_pixels.is_none());
    assert!(
        second
            .metadata
            .iter()
            .any(|field| field.path == "duration_ms")
    );
    assert!(second.metadata.iter().any(|field| field.path == "digest"));
    assert!(animation_has_differences(&animation));
}

#[test]
fn animation_frame_cap_marks_truncation() {
    let frames: Vec<(RgbaImage, u64)> = (0..=MAX_ANIMATION_FRAMES)
        .map(|index| (solid(1, 1, [(index % 255) as u8, 0, 0, 255]), 10))
        .collect();
    let bytes = encode_gif(&frames);
    let animation = compare_animations(&bytes, &bytes, 0.0).expect("animated diff");
    assert!(animation.truncated);
    assert!(animation.left_frame_count > MAX_ANIMATION_FRAMES as u64);
    assert_eq!(animation.frames_compared, MAX_ANIMATION_FRAMES);
    assert_eq!(animation.frames.len(), MAX_ANIMATION_FRAMES);
}

#[test]
fn still_image_diff_json_stays_additive() {
    let image = solid(2, 2, [1, 2, 3, 255]);
    let diff = crate::diff::image::compare_rgba(&image, &image);
    let value = serde_json::to_value(&diff).unwrap();
    assert!(value.get("metadata_only").is_none());
    assert!(value.get("animation").is_none());
}

#[test]
fn still_images_return_no_animation_diff() {
    let mut left = Vec::new();
    let mut right = Vec::new();
    let image = image::DynamicImage::ImageRgba8(solid(2, 2, [10, 20, 30, 255]));
    image
        .write_to(
            &mut std::io::Cursor::new(&mut left),
            image::ImageFormat::Png,
        )
        .unwrap();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut right),
            image::ImageFormat::Png,
        )
        .unwrap();
    assert!(compare_animations(&left, &right, 0.0).is_none());

    // A still PNG compared with an animated APNG still yields frame-level data.
    let apng = encode_apng(&[
        ApngFrame {
            image: solid(2, 2, [10, 20, 30, 255]),
            delay_num: 1,
            delay_den: 10,
            dispose: 0,
            blend: 0,
        },
        ApngFrame {
            image: solid(2, 2, [200, 20, 30, 255]),
            delay_num: 1,
            delay_den: 10,
            dispose: 0,
            blend: 0,
        },
    ]);
    let animation = compare_animations(&left, &apng, 0.0).expect("static vs animated");
    assert_eq!(animation.left_frame_count, 1);
    assert_eq!(animation.right_frame_count, 2);
    assert_eq!(animation.frames_compared, 2);
    assert!(animation.frames_changed >= 1);
    assert_eq!(animation.frames[0].differing_pixels, Some(0));
    assert_eq!(animation.frames[1].differing_pixels, Some(4));
}
