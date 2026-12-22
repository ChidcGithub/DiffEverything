//! Image container metadata inspection.
//!
//! Parses container headers directly instead of decoding pixels so metadata
//! that is normally lost during re-encoding (frame counts, loop counts,
//! animation timing, alpha flags) remains available for semantic diffs.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const MAX_ITERATIONS: usize = 1_000_000;
const MAX_FRAMES: u64 = 1_000_000;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG_SOF_MARKERS: [u8; 13] = [
    0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf,
];

/// Inspect an image container and return deterministic metadata.
///
/// Supported containers are PNG/APNG, GIF, WebP, JPEG, BMP, TIFF and
/// AVIF/HEIC/HEIF (ISOBMFF metadata only). Only container/header metadata is
/// parsed; pixel payloads are never decoded. Malformed, truncated or
/// unrecognized inputs return an error string.
pub fn inspect_image(bytes: &[u8]) -> Result<Value, String> {
    if bytes.starts_with(PNG_SIGNATURE) {
        return parse_png(bytes);
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && isobmff_image_brand(bytes).is_some() {
        return parse_isobmff_image(bytes);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return parse_gif(bytes);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return parse_webp(bytes);
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        return parse_jpeg(bytes);
    }
    if bytes.starts_with(b"BM") {
        return parse_bmp(bytes);
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return parse_tiff(bytes);
    }
    Err("unrecognized image container".to_string())
}

struct Budget {
    remaining: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            remaining: MAX_ITERATIONS,
        }
    }

    fn step(&mut self, context: &str) -> Result<(), String> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or_else(|| format!("{context}: parsing limit exceeded"))?;
        Ok(())
    }
}

fn base_image(
    format: &str,
    width: u32,
    height: u32,
    frames: u64,
    animated: bool,
) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("format".to_string(), Value::String(format.to_string()));
    map.insert("width".to_string(), Value::from(width));
    map.insert("height".to_string(), Value::from(height));
    map.insert("frames".to_string(), Value::from(frames));
    map.insert("animated".to_string(), Value::Bool(animated));
    map
}

fn slice_at<'a>(
    bytes: &'a [u8],
    offset: usize,
    len: usize,
    context: &str,
) -> Result<&'a [u8], String> {
    let end = offset
        .checked_add(len)
        .ok_or_else(|| format!("{context}: offset overflow"))?;
    bytes
        .get(offset..end)
        .ok_or_else(|| format!("{context}: truncated data"))
}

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

fn parse_png(bytes: &[u8]) -> Result<Value, String> {
    if !bytes.starts_with(PNG_SIGNATURE) {
        return Err("invalid PNG signature".to_string());
    }

    let mut offset = PNG_SIGNATURE.len();
    let mut budget = Budget::new();
    let mut chunk_index = 0usize;
    let mut ihdr: Option<(u32, u32, u8, u8)> = None;
    let mut idat_seen = false;
    let mut iend_seen = false;
    let mut trns_seen = false;
    let mut actl: Option<(u32, u32)> = None;
    let mut fctl_count: u64 = 0;
    let mut animation_hasher = Sha256::new();

    while offset < bytes.len() {
        budget.step("PNG chunk")?;
        let header = slice_at(bytes, offset, 8, "PNG chunk header")?;
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let chunk_type: [u8; 4] = [header[4], header[5], header[6], header[7]];
        if !chunk_type.iter().all(|byte| byte.is_ascii_alphabetic()) {
            return Err("invalid PNG chunk type".to_string());
        }
        let data_start = offset
            .checked_add(8)
            .ok_or_else(|| "PNG chunk offset overflow".to_string())?;
        let data_end = data_start
            .checked_add(length)
            .ok_or_else(|| "PNG chunk length overflow".to_string())?;
        let chunk_end = data_end
            .checked_add(4)
            .ok_or_else(|| "PNG chunk length overflow".to_string())?;
        if chunk_end > bytes.len() {
            return Err("truncated PNG chunk".to_string());
        }
        let data = &bytes[data_start..data_end];
        offset = chunk_end;

        if chunk_index == 0 && &chunk_type != b"IHDR" {
            return Err("PNG does not start with an IHDR chunk".to_string());
        }

        match &chunk_type {
            b"IHDR" => {
                if chunk_index != 0 {
                    return Err("PNG IHDR chunk is not the first chunk".to_string());
                }
                if length != 13 {
                    return Err(format!("invalid PNG IHDR length {length}"));
                }
                let width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                let height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                if width == 0 || height == 0 || width > 0x7fff_ffff || height > 0x7fff_ffff {
                    return Err("invalid PNG dimensions".to_string());
                }
                let bit_depth = data[8];
                let color_type = data[9];
                let valid_depth = match color_type {
                    0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
                    2 | 4 | 6 => matches!(bit_depth, 8 | 16),
                    3 => matches!(bit_depth, 1 | 2 | 4 | 8),
                    _ => false,
                };
                if !valid_depth {
                    return Err(format!(
                        "invalid PNG color type {color_type} with bit depth {bit_depth}"
                    ));
                }
                if data[10] != 0 || data[11] != 0 || data[12] > 1 {
                    return Err(
                        "unsupported PNG compression, filter, or interlace method".to_string()
                    );
                }
                ihdr = Some((width, height, bit_depth, color_type));
            }
            b"IDAT" => {
                idat_seen = true;
            }
            b"IEND" => {
                if length != 0 {
                    return Err("PNG IEND chunk must be empty".to_string());
                }
                iend_seen = true;
            }
            b"acTL" => {
                if actl.is_some() {
                    return Err("duplicate PNG acTL chunk".to_string());
                }
                if idat_seen {
                    return Err("PNG acTL chunk appears after IDAT".to_string());
                }
                if length != 8 {
                    return Err(format!("invalid PNG acTL length {length}"));
                }
                let num_frames = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                let num_plays = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                if num_frames == 0 || u64::from(num_frames) > MAX_FRAMES {
                    return Err("invalid APNG frame count".to_string());
                }
                actl = Some((num_frames, num_plays));
                animation_hasher.update(b"acTL");
                animation_hasher.update(data);
            }
            b"fcTL" => {
                if actl.is_none() {
                    return Err("PNG fcTL chunk appears before acTL".to_string());
                }
                if length != 26 {
                    return Err(format!("invalid PNG fcTL length {length}"));
                }
                let frame_width = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                let frame_height = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
                if frame_width == 0 || frame_height == 0 {
                    return Err("invalid APNG frame dimensions".to_string());
                }
                fctl_count += 1;
                if fctl_count > MAX_FRAMES {
                    return Err("APNG frame control count exceeds parsing limit".to_string());
                }
                animation_hasher.update(b"fcTL");
                animation_hasher.update(data);
            }
            b"tRNS" => {
                trns_seen = true;
            }
            _ => {}
        }

        chunk_index += 1;
        if iend_seen {
            break;
        }
    }

    if !iend_seen {
        return Err("truncated PNG: missing IEND chunk".to_string());
    }
    let (width, height, bit_depth, color_type) =
        ihdr.ok_or_else(|| "PNG missing IHDR chunk".to_string())?;
    if !idat_seen {
        return Err("PNG missing IDAT image data".to_string());
    }

    let has_alpha = matches!(color_type, 4 | 6) || trns_seen;
    let map = if let Some((num_frames, num_plays)) = actl {
        if fctl_count != u64::from(num_frames) {
            return Err(format!(
                "APNG frame control count {fctl_count} does not match acTL frame count {num_frames}"
            ));
        }
        let mut map = base_image("apng", width, height, u64::from(num_frames), true);
        map.insert("bit_depth".to_string(), Value::from(u32::from(bit_depth)));
        map.insert("color_type".to_string(), Value::from(u32::from(color_type)));
        map.insert("loop_count".to_string(), Value::from(num_plays));
        map.insert("has_alpha".to_string(), Value::Bool(has_alpha));
        map.insert(
            "animation_sha256".to_string(),
            Value::String(sha256_hex(&animation_hasher)),
        );
        map
    } else {
        let mut map = base_image("png", width, height, 1, false);
        map.insert("bit_depth".to_string(), Value::from(u32::from(bit_depth)));
        map.insert("color_type".to_string(), Value::from(u32::from(color_type)));
        map.insert("has_alpha".to_string(), Value::Bool(has_alpha));
        map
    };
    Ok(Value::Object(map))
}

fn skip_gif_sub_blocks(
    bytes: &[u8],
    offset: &mut usize,
    budget: &mut Budget,
) -> Result<(), String> {
    loop {
        budget.step("GIF sub-block")?;
        let size = *bytes
            .get(*offset)
            .ok_or_else(|| "truncated GIF sub-block".to_string())?;
        *offset += 1;
        if size == 0 {
            return Ok(());
        }
        let next = (*offset)
            .checked_add(usize::from(size))
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "truncated GIF sub-block data".to_string())?;
        *offset = next;
    }
}

fn parse_gif(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 13 {
        return Err("truncated GIF logical screen descriptor".to_string());
    }
    if &bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a" {
        return Err("invalid GIF signature".to_string());
    }
    let width = u16::from_le_bytes([bytes[6], bytes[7]]);
    let height = u16::from_le_bytes([bytes[8], bytes[9]]);
    if width == 0 || height == 0 {
        return Err("invalid GIF logical screen dimensions".to_string());
    }
    let packed = bytes[10];
    let bit_depth = ((packed >> 4) & 0x07) + 1;
    let mut offset = 13usize;
    if packed & 0x80 != 0 {
        let table_bytes = 3usize * (2usize << usize::from(packed & 0x07));
        let table_end = offset
            .checked_add(table_bytes)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "truncated GIF global color table".to_string())?;
        offset = table_end;
    }

    let mut frames: u64 = 0;
    let mut loop_count: Option<u16> = None;
    let mut has_alpha = false;
    let mut terminated = false;
    let mut budget = Budget::new();
    let mut animation_hasher = Sha256::new();

    while offset < bytes.len() {
        budget.step("GIF block")?;
        let introducer = bytes[offset];
        offset += 1;
        match introducer {
            0x2c => {
                let descriptor = slice_at(bytes, offset, 9, "GIF image descriptor")?;
                let frame_width = u16::from_le_bytes([descriptor[4], descriptor[5]]);
                let frame_height = u16::from_le_bytes([descriptor[6], descriptor[7]]);
                if frame_width == 0 || frame_height == 0 {
                    return Err("invalid GIF frame dimensions".to_string());
                }
                let descriptor_packed = descriptor[8];
                offset += 9;
                if descriptor_packed & 0x80 != 0 {
                    let table_bytes = 3usize * (2usize << usize::from(descriptor_packed & 0x07));
                    let table_end = offset
                        .checked_add(table_bytes)
                        .filter(|end| *end <= bytes.len())
                        .ok_or_else(|| "truncated GIF local color table".to_string())?;
                    offset = table_end;
                }
                let min_code_size = *bytes
                    .get(offset)
                    .ok_or_else(|| "truncated GIF image data".to_string())?;
                if min_code_size == 0 || min_code_size > 11 {
                    return Err(format!("invalid GIF LZW minimum code size {min_code_size}"));
                }
                offset += 1;
                skip_gif_sub_blocks(bytes, &mut offset, &mut budget)?;
                frames = frames
                    .checked_add(1)
                    .ok_or_else(|| "GIF frame count overflow".to_string())?;
                if frames > MAX_FRAMES {
                    return Err("GIF frame count exceeds parsing limit".to_string());
                }
            }
            0x21 => {
                let label = *bytes
                    .get(offset)
                    .ok_or_else(|| "truncated GIF extension".to_string())?;
                offset += 1;
                match label {
                    0xf9 => {
                        let extension_start = offset;
                        let block_size = *bytes
                            .get(offset)
                            .ok_or_else(|| "truncated GIF graphic control extension".to_string())?;
                        if block_size != 4 {
                            return Err(format!(
                                "invalid GIF graphic control extension block size {block_size}"
                            ));
                        }
                        offset += 1;
                        let control = slice_at(bytes, offset, 4, "GIF graphic control extension")?;
                        offset += 4;
                        let terminator = *bytes
                            .get(offset)
                            .ok_or_else(|| "truncated GIF graphic control extension".to_string())?;
                        if terminator != 0 {
                            return Err("GIF graphic control extension is missing its terminator"
                                .to_string());
                        }
                        offset += 1;
                        if control[0] & 0x01 != 0 {
                            has_alpha = true;
                        }
                        animation_hasher.update(b"GCE");
                        animation_hasher.update(&bytes[extension_start..offset]);
                    }
                    0xff => {
                        let extension_start = offset;
                        let first_size =
                            usize::from(*bytes.get(offset).ok_or_else(|| {
                                "truncated GIF application extension".to_string()
                            })?);
                        offset += 1;
                        let app_id =
                            slice_at(bytes, offset, first_size, "GIF application extension")?;
                        offset += first_size;
                        let mut app_loop: Option<u16> = None;
                        if first_size > 0 {
                            loop {
                                budget.step("GIF sub-block")?;
                                let block_size = usize::from(
                                    *bytes
                                        .get(offset)
                                        .ok_or_else(|| "truncated GIF sub-block".to_string())?,
                                );
                                offset += 1;
                                if block_size == 0 {
                                    break;
                                }
                                let block =
                                    slice_at(bytes, offset, block_size, "GIF sub-block data")?;
                                offset += block_size;
                                if first_size == 11
                                    && app_id == b"NETSCAPE2.0".as_slice()
                                    && block_size == 3
                                    && block[0] == 0x01
                                {
                                    app_loop = Some(u16::from_le_bytes([block[1], block[2]]));
                                }
                            }
                        }
                        if first_size == 11 && app_id == b"NETSCAPE2.0".as_slice() {
                            if let Some(value) = app_loop {
                                loop_count = Some(value);
                            }
                            animation_hasher.update(b"NETSCAPE");
                            animation_hasher.update(&bytes[extension_start..offset]);
                        }
                    }
                    _ => {
                        skip_gif_sub_blocks(bytes, &mut offset, &mut budget)?;
                    }
                }
            }
            0x3b => {
                terminated = true;
                break;
            }
            other => {
                return Err(format!("invalid GIF block introducer 0x{other:02x}"));
            }
        }
    }

    if !terminated {
        return Err("truncated GIF: missing trailer".to_string());
    }
    if frames == 0 {
        return Err("GIF contains no image frames".to_string());
    }

    let animated = frames > 1;
    let mut map = base_image("gif", u32::from(width), u32::from(height), frames, animated);
    map.insert("bit_depth".to_string(), Value::from(u32::from(bit_depth)));
    map.insert(
        "color_type".to_string(),
        Value::String("indexed".to_string()),
    );
    map.insert("has_alpha".to_string(), Value::Bool(has_alpha));
    if let Some(value) = loop_count {
        map.insert("loop_count".to_string(), Value::from(u32::from(value)));
    }
    if animated {
        map.insert(
            "animation_sha256".to_string(),
            Value::String(sha256_hex(&animation_hasher)),
        );
    }
    Ok(Value::Object(map))
}

struct Vp8xInfo {
    width: u32,
    height: u32,
    alpha: bool,
    animation: bool,
}

fn u24_le(bytes: &[u8], offset: usize, context: &str) -> Result<u32, String> {
    let raw = slice_at(bytes, offset, 3, context)?;
    Ok(u32::from(raw[0]) | (u32::from(raw[1]) << 8) | (u32::from(raw[2]) << 16))
}

fn parse_webp(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err("unrecognized RIFF container".to_string());
    }
    let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if riff_size < 4 {
        return Err("invalid WebP RIFF size".to_string());
    }
    let riff_end = riff_size
        .checked_add(8)
        .ok_or_else(|| "WebP RIFF size overflow".to_string())?;
    if riff_end > bytes.len() {
        return Err("truncated WebP: RIFF size exceeds input".to_string());
    }

    let mut offset = 12usize;
    let mut budget = Budget::new();
    let mut vp8x: Option<Vp8xInfo> = None;
    let mut vp8_dims: Option<(u32, u32)> = None;
    let mut vp8l: Option<(u32, u32, bool)> = None;
    let mut anim_loop: Option<u16> = None;
    let mut anmf_count: u64 = 0;
    let mut animation_hasher = Sha256::new();

    while offset < riff_end {
        budget.step("WebP chunk")?;
        if riff_end - offset < 8 {
            return Err("truncated WebP chunk header".to_string());
        }
        let fourcc = [
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ];
        let chunk_size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        let data_end = data_start
            .checked_add(chunk_size)
            .ok_or_else(|| "WebP chunk size overflow".to_string())?;
        if data_end > riff_end {
            return Err("truncated WebP chunk payload".to_string());
        }
        let padded_end = data_end
            .checked_add(chunk_size & 1)
            .ok_or_else(|| "WebP chunk size overflow".to_string())?;
        if padded_end > riff_end {
            return Err("truncated WebP chunk padding".to_string());
        }
        let data = &bytes[data_start..data_end];

        match &fourcc {
            b"VP8X" => {
                if vp8x.is_some() {
                    return Err("duplicate WebP VP8X chunk".to_string());
                }
                if data.len() < 10 {
                    return Err("truncated WebP VP8X chunk".to_string());
                }
                let flags = data[0];
                let width = 1 + u24_le(data, 4, "WebP VP8X canvas width")?;
                let height = 1 + u24_le(data, 7, "WebP VP8X canvas height")?;
                vp8x = Some(Vp8xInfo {
                    width,
                    height,
                    alpha: flags & 0x10 != 0,
                    animation: flags & 0x02 != 0,
                });
            }
            b"VP8 " => {
                if data.len() < 10 {
                    return Err("truncated WebP VP8 chunk".to_string());
                }
                if data[0] & 0x01 != 0 {
                    return Err("WebP VP8 chunk is not a key frame".to_string());
                }
                if data[3] != 0x9d || data[4] != 0x01 || data[5] != 0x2a {
                    return Err("invalid WebP VP8 start code".to_string());
                }
                let width = u32::from(u16::from_le_bytes([data[6], data[7]]) & 0x3fff);
                let height = u32::from(u16::from_le_bytes([data[8], data[9]]) & 0x3fff);
                if width == 0 || height == 0 {
                    return Err("invalid WebP VP8 dimensions".to_string());
                }
                if vp8_dims.is_none() {
                    vp8_dims = Some((width, height));
                }
            }
            b"VP8L" => {
                if data.len() < 5 {
                    return Err("truncated WebP VP8L chunk".to_string());
                }
                if data[0] != 0x2f {
                    return Err("invalid WebP VP8L signature".to_string());
                }
                let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
                if bits >> 29 != 0 {
                    return Err("unsupported WebP VP8L version".to_string());
                }
                let width = (bits & 0x3fff) + 1;
                let height = ((bits >> 14) & 0x3fff) + 1;
                let alpha = (bits >> 28) & 1 != 0;
                if vp8l.is_none() {
                    vp8l = Some((width, height, alpha));
                }
            }
            b"ANIM" => {
                if anim_loop.is_some() {
                    return Err("duplicate WebP ANIM chunk".to_string());
                }
                if data.len() < 6 {
                    return Err("truncated WebP ANIM chunk".to_string());
                }
                anim_loop = Some(u16::from_le_bytes([data[4], data[5]]));
                animation_hasher.update(b"ANIM");
                animation_hasher.update(data);
            }
            b"ANMF" => {
                if data.len() < 16 {
                    return Err("truncated WebP ANMF frame header".to_string());
                }
                anmf_count += 1;
                if anmf_count > MAX_FRAMES {
                    return Err("WebP animation frame count exceeds parsing limit".to_string());
                }
                animation_hasher.update(b"ANMF");
                animation_hasher.update(&data[..16]);
            }
            _ => {}
        }
        offset = padded_end;
    }

    let (width, height) = if let Some(info) = &vp8x {
        (info.width, info.height)
    } else if let Some(dims) = vp8_dims {
        dims
    } else if let Some((width, height, _)) = vp8l {
        (width, height)
    } else {
        return Err("WebP missing image dimensions".to_string());
    };
    if width == 0 || height == 0 {
        return Err("invalid WebP dimensions".to_string());
    }
    let has_alpha = if let Some(info) = &vp8x {
        info.alpha
    } else if let Some((_, _, alpha)) = vp8l {
        alpha
    } else {
        false
    };
    let animation_flag = vp8x.as_ref().is_some_and(|info| info.animation);
    let animated = animation_flag || anim_loop.is_some() || anmf_count > 0;

    let map = if animated {
        if vp8x.is_none() {
            return Err("animated WebP is missing its VP8X chunk".to_string());
        }
        let loop_value =
            anim_loop.ok_or_else(|| "animated WebP is missing its ANIM chunk".to_string())?;
        if anmf_count == 0 {
            return Err("animated WebP contains no ANMF frames".to_string());
        }
        let mut map = base_image("webp", width, height, anmf_count, true);
        map.insert("has_alpha".to_string(), Value::Bool(has_alpha));
        map.insert("loop_count".to_string(), Value::from(u32::from(loop_value)));
        map.insert(
            "animation_sha256".to_string(),
            Value::String(sha256_hex(&animation_hasher)),
        );
        map
    } else {
        let mut map = base_image("webp", width, height, 1, false);
        map.insert("has_alpha".to_string(), Value::Bool(has_alpha));
        map
    };
    Ok(Value::Object(map))
}

fn parse_jpeg(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 2 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return Err("invalid JPEG SOI marker".to_string());
    }
    let mut offset = 2usize;
    let mut budget = Budget::new();
    let mut frame: Option<(u32, u32, u8)> = None;
    let mut finished = false;

    while offset < bytes.len() {
        budget.step("JPEG marker")?;
        if bytes[offset] != 0xff {
            return Err("JPEG marker does not start with 0xFF".to_string());
        }
        while offset < bytes.len() && bytes[offset] == 0xff {
            offset += 1;
        }
        if offset >= bytes.len() {
            return Err("truncated JPEG marker".to_string());
        }
        let marker = bytes[offset];
        offset += 1;
        match marker {
            0xd9 => {
                finished = true;
                break;
            }
            0x01 | 0xd0..=0xd7 => continue,
            0xd8 => return Err("unexpected JPEG SOI marker".to_string()),
            0x00 => return Err("invalid JPEG marker 0x00".to_string()),
            _ => {}
        }

        let length_bytes = slice_at(bytes, offset, 2, "JPEG segment length")?;
        let length = usize::from(u16::from_be_bytes([length_bytes[0], length_bytes[1]]));
        if length < 2 {
            return Err(format!("invalid JPEG segment length {length}"));
        }
        let segment_end = offset
            .checked_add(length)
            .ok_or_else(|| "JPEG segment length overflow".to_string())?;
        if segment_end > bytes.len() {
            return Err("truncated JPEG segment".to_string());
        }
        let payload = &bytes[offset + 2..segment_end];
        offset = segment_end;

        if JPEG_SOF_MARKERS.contains(&marker) {
            if payload.len() < 6 {
                return Err("truncated JPEG SOF segment".to_string());
            }
            let precision = payload[0];
            let height = u32::from(u16::from_be_bytes([payload[1], payload[2]]));
            let width = u32::from(u16::from_be_bytes([payload[3], payload[4]]));
            let components = payload[5];
            if precision == 0 || width == 0 || height == 0 || components == 0 {
                return Err("invalid JPEG SOF dimensions or precision".to_string());
            }
            if frame.is_none() {
                frame = Some((width, height, precision));
            }
        } else if marker == 0xda {
            finished = true;
            break;
        }
    }

    if !finished {
        return Err("truncated JPEG: missing SOS or EOI marker".to_string());
    }
    let (width, height, bit_depth) =
        frame.ok_or_else(|| "JPEG missing SOF frame header".to_string())?;
    let mut map = base_image("jpeg", width, height, 1, false);
    map.insert("bit_depth".to_string(), Value::from(u32::from(bit_depth)));
    Ok(Value::Object(map))
}

fn validate_bmp_bit_count(bit_depth: u16) -> Result<(), String> {
    if matches!(bit_depth, 1 | 4 | 8 | 16 | 24 | 32) {
        Ok(())
    } else {
        Err(format!("unsupported BMP bit depth {bit_depth}"))
    }
}

fn parse_bmp(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 18 {
        return Err("truncated BMP header".to_string());
    }
    if &bytes[0..2] != b"BM" {
        return Err("invalid BMP signature".to_string());
    }
    let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]) as usize;

    if dib_size == 12 {
        if bytes.len() < 14 + 12 {
            return Err("truncated BMP core header".to_string());
        }
        let width = u32::from(u16::from_le_bytes([bytes[18], bytes[19]]));
        let height = u32::from(u16::from_le_bytes([bytes[20], bytes[21]]));
        let bit_depth = u16::from_le_bytes([bytes[24], bytes[25]]);
        if width == 0 || height == 0 {
            return Err("invalid BMP dimensions".to_string());
        }
        validate_bmp_bit_count(bit_depth)?;
        let mut map = base_image("bmp", width, height, 1, false);
        map.insert("bit_depth".to_string(), Value::from(u32::from(bit_depth)));
        return Ok(Value::Object(map));
    }

    if !matches!(dib_size, 40 | 52 | 56 | 64 | 108 | 124) {
        return Err(format!("unsupported BMP DIB header size {dib_size}"));
    }
    let header_end = 14usize
        .checked_add(dib_size)
        .ok_or_else(|| "BMP header size overflow".to_string())?;
    if bytes.len() < header_end {
        return Err(format!(
            "truncated BMP DIB header: expected {dib_size} bytes"
        ));
    }
    let width_raw = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
    let height_raw = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
    let bit_depth = u16::from_le_bytes([bytes[28], bytes[29]]);
    if width_raw <= 0 || height_raw == 0 || height_raw == i32::MIN {
        return Err("invalid BMP dimensions".to_string());
    }
    let width = width_raw as u32;
    let height = height_raw.unsigned_abs();
    validate_bmp_bit_count(bit_depth)?;
    let mut map = base_image("bmp", width, height, 1, false);
    map.insert("bit_depth".to_string(), Value::from(u32::from(bit_depth)));
    Ok(Value::Object(map))
}

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn u16(self, bytes: &[u8], offset: usize, context: &str) -> Result<u16, String> {
        let raw = slice_at(bytes, offset, 2, context)?;
        Ok(match self {
            Self::Little => u16::from_le_bytes([raw[0], raw[1]]),
            Self::Big => u16::from_be_bytes([raw[0], raw[1]]),
        })
    }

    fn u32(self, bytes: &[u8], offset: usize, context: &str) -> Result<u32, String> {
        let raw = slice_at(bytes, offset, 4, context)?;
        Ok(match self {
            Self::Little => u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
            Self::Big => u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]),
        })
    }
}

fn read_tiff_scalar(
    bytes: &[u8],
    endian: Endian,
    value_type: u16,
    count: u32,
    value_offset: usize,
    context: &str,
) -> Result<u32, String> {
    if count != 1 {
        return Err(format!(
            "{context}: expected a single value, found {count} values"
        ));
    }
    match value_type {
        3 => Ok(u32::from(endian.u16(bytes, value_offset, context)?)),
        4 => endian.u32(bytes, value_offset, context),
        _ => Err(format!(
            "{context}: unsupported TIFF field type {value_type}"
        )),
    }
}

fn read_tiff_bits_per_sample(
    bytes: &[u8],
    endian: Endian,
    value_type: u16,
    count: u32,
    value_offset: usize,
) -> Result<Option<u32>, String> {
    let element_size = match value_type {
        3 => 2usize,
        4 => 4usize,
        _ => {
            return Err(format!(
                "TIFF BitsPerSample: unsupported field type {value_type}"
            ));
        }
    };
    if count == 0 || count > 64 {
        return Err(format!("TIFF BitsPerSample: invalid sample count {count}"));
    }
    let count = count as usize;
    let total_bytes = count
        .checked_mul(element_size)
        .ok_or_else(|| "TIFF BitsPerSample size overflow".to_string())?;
    let data_offset = if total_bytes <= 4 {
        value_offset
    } else {
        endian.u32(bytes, value_offset, "TIFF BitsPerSample")? as usize
    };
    if total_bytes > 4 {
        let end = data_offset
            .checked_add(total_bytes)
            .ok_or_else(|| "TIFF BitsPerSample offset overflow".to_string())?;
        if end > bytes.len() {
            return Err("truncated TIFF BitsPerSample data".to_string());
        }
    }
    let mut first: Option<u32> = None;
    let mut uniform = true;
    for index in 0..count {
        let offset = data_offset
            .checked_add(index * element_size)
            .ok_or_else(|| "TIFF BitsPerSample offset overflow".to_string())?;
        let value = match value_type {
            3 => u32::from(endian.u16(bytes, offset, "TIFF BitsPerSample")?),
            _ => endian.u32(bytes, offset, "TIFF BitsPerSample")?,
        };
        match first {
            None => first = Some(value),
            Some(expected) if expected != value => uniform = false,
            Some(_) => {}
        }
    }
    Ok(if uniform { first } else { None })
}

fn parse_tiff(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 8 {
        return Err("truncated TIFF header".to_string());
    }
    let endian = match &bytes[0..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => return Err("invalid TIFF byte order marker".to_string()),
    };
    let magic = endian.u16(bytes, 2, "TIFF header")?;
    if magic != 42 {
        return Err(format!("invalid TIFF magic number {magic}"));
    }
    let ifd_offset = endian.u32(bytes, 4, "TIFF header")? as usize;
    if ifd_offset < 8 {
        return Err("invalid TIFF IFD offset".to_string());
    }
    let entry_count = usize::from(endian.u16(bytes, ifd_offset, "TIFF IFD")?);
    if entry_count == 0 {
        return Err("TIFF IFD contains no entries".to_string());
    }
    let entries_start = ifd_offset
        .checked_add(2)
        .ok_or_else(|| "TIFF IFD offset overflow".to_string())?;
    let entries_size = entry_count
        .checked_mul(12)
        .ok_or_else(|| "TIFF IFD size overflow".to_string())?;
    let entries_end = entries_start
        .checked_add(entries_size)
        .ok_or_else(|| "TIFF IFD size overflow".to_string())?;
    if entries_end > bytes.len() {
        return Err("truncated TIFF IFD entries".to_string());
    }

    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut bit_depth: Option<u32> = None;
    let mut bits_seen = false;
    let mut samples_seen = false;

    for index in 0..entry_count {
        let entry_offset = entries_start + index * 12;
        let tag = endian.u16(bytes, entry_offset, "TIFF IFD entry")?;
        let value_type = endian.u16(bytes, entry_offset + 2, "TIFF IFD entry")?;
        let count = endian.u32(bytes, entry_offset + 4, "TIFF IFD entry")?;
        let value_offset = entry_offset + 8;
        match tag {
            256 => {
                if width.is_some() {
                    return Err("duplicate TIFF ImageWidth tag".to_string());
                }
                width = Some(read_tiff_scalar(
                    bytes,
                    endian,
                    value_type,
                    count,
                    value_offset,
                    "TIFF ImageWidth",
                )?);
            }
            257 => {
                if height.is_some() {
                    return Err("duplicate TIFF ImageLength tag".to_string());
                }
                height = Some(read_tiff_scalar(
                    bytes,
                    endian,
                    value_type,
                    count,
                    value_offset,
                    "TIFF ImageLength",
                )?);
            }
            258 => {
                if bits_seen {
                    return Err("duplicate TIFF BitsPerSample tag".to_string());
                }
                bits_seen = true;
                bit_depth =
                    read_tiff_bits_per_sample(bytes, endian, value_type, count, value_offset)?;
            }
            262 => {
                if samples_seen {
                    return Err("duplicate TIFF SamplesPerPixel tag".to_string());
                }
                samples_seen = true;
                let _ = read_tiff_scalar(
                    bytes,
                    endian,
                    value_type,
                    count,
                    value_offset,
                    "TIFF SamplesPerPixel",
                )?;
            }
            _ => {}
        }
    }

    let width = width.ok_or_else(|| "TIFF missing ImageWidth tag".to_string())?;
    let height = height.ok_or_else(|| "TIFF missing ImageLength tag".to_string())?;
    if width == 0 || height == 0 {
        return Err("invalid TIFF dimensions".to_string());
    }
    let mut map = base_image("tiff", width, height, 1, false);
    if let Some(depth) = bit_depth {
        map.insert("bit_depth".to_string(), Value::from(depth));
    }
    Ok(Value::Object(map))
}

// ---------------------------------------------------------------------------
// ISOBMFF (AVIF / HEIC / HEIF) metadata
// ---------------------------------------------------------------------------

const MAX_ISOBMFF_DEPTH: usize = 32;
const MAX_ISOBMFF_BOXES: usize = 100_000;
const MAX_ISOBMFF_ITEMS: usize = 4096;
const MAX_ISOBMFF_PROPERTIES: usize = 4096;
const MAX_ISOBMFF_TRACKS: usize = 256;
const MAX_ISOBMFF_BRANDS: usize = 64;
const MAX_ISOBMFF_TEXT: usize = 4096;

fn isobmff_image_brand(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let declared = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let limit = if declared >= 16 && declared <= bytes.len() {
        declared
    } else {
        bytes.len().min(128)
    };
    let limit = limit.min(16 + 4 * 16);
    let mut brands: Vec<&[u8]> = vec![&bytes[8..12]];
    let mut offset = 16usize;
    while offset + 4 <= limit && brands.len() < MAX_ISOBMFF_BRANDS {
        brands.push(&bytes[offset..offset + 4]);
        offset += 4;
    }
    classify_isobmff_brands(&brands)
}

fn classify_isobmff_brands(brands: &[&[u8]]) -> Option<&'static str> {
    const AVIF: [&[u8]; 2] = [b"avif", b"avis"];
    const HEIC: [&[u8]; 8] = [
        b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs",
    ];
    const HEIF: [&[u8]; 3] = [b"mif1", b"msf1", b"heif"];
    if brands.iter().any(|brand| AVIF.contains(brand)) {
        return Some("avif");
    }
    if brands.iter().any(|brand| HEIC.contains(brand)) {
        return Some("heic");
    }
    if brands.iter().any(|brand| HEIF.contains(brand)) {
        return Some("heif");
    }
    None
}

fn fourcc_string(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &byte in bytes.iter().take(4) {
        if (0x20..=0x7e).contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("\\x{byte:02x}"));
        }
    }
    out
}

fn be_u16_at(bytes: &[u8], offset: usize, context: &str) -> Result<u16, String> {
    let raw = slice_at(bytes, offset, 2, context)?;
    Ok(u16::from_be_bytes([raw[0], raw[1]]))
}

fn be_u32_at(bytes: &[u8], offset: usize, context: &str) -> Result<u32, String> {
    let raw = slice_at(bytes, offset, 4, context)?;
    Ok(u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn be_u64_at(bytes: &[u8], offset: usize, context: &str) -> Result<u64, String> {
    let raw = slice_at(bytes, offset, 8, context)?;
    Ok(u64::from_be_bytes([
        raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
    ]))
}

struct IsoBox {
    typ: [u8; 4],
    payload: usize,
    end: usize,
}

fn read_iso_box(
    bytes: &[u8],
    offset: usize,
    parent_end: usize,
    budget: &mut Budget,
) -> Result<IsoBox, String> {
    budget.step("ISOBMFF box")?;
    if parent_end.saturating_sub(offset) < 8 {
        return Err("truncated ISOBMFF box header".to_string());
    }
    let size32 = be_u32_at(bytes, offset, "ISOBMFF box size")? as usize;
    let typ_bytes = slice_at(bytes, offset + 4, 4, "ISOBMFF box type")?;
    let typ = [typ_bytes[0], typ_bytes[1], typ_bytes[2], typ_bytes[3]];
    let (size, header) = match size32 {
        0 => (parent_end - offset, 8usize),
        1 => {
            if parent_end.saturating_sub(offset) < 16 {
                return Err("truncated ISOBMFF large box header".to_string());
            }
            let large = be_u64_at(bytes, offset + 8, "ISOBMFF large box size")?;
            let large = usize::try_from(large)
                .map_err(|_| "ISOBMFF box size exceeds address space".to_string())?;
            (large, 16usize)
        }
        other => (other, 8usize),
    };
    if size < header {
        return Err("invalid ISOBMFF box size".to_string());
    }
    let end = offset
        .checked_add(size)
        .ok_or_else(|| "ISOBMFF box offset overflow".to_string())?;
    if end > parent_end {
        return Err("ISOBMFF box exceeds parent bounds".to_string());
    }
    let payload = offset
        .checked_add(header)
        .ok_or_else(|| "ISOBMFF box header overflow".to_string())?;
    Ok(IsoBox { typ, payload, end })
}

#[derive(Debug, Clone, Default)]
struct IsoTrack {
    handler: Option<String>,
    codec: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    duration_ms: Option<u64>,
    sample_count: Option<u32>,
    aux_type: Option<String>,
    aux_alpha: bool,
}

#[derive(Debug)]
enum IsoProperty {
    Ispe {
        width: u32,
        height: u32,
    },
    Pixi {
        bits: Vec<u8>,
    },
    Av1c {
        bit_depth: u32,
        chroma: String,
    },
    Hvcc {
        bit_depth: u32,
        chroma: String,
    },
    Irot(u8),
    Imir(u8),
    AuxC(String),
    Colr {
        primaries: u16,
        transfer: u16,
        matrix: u16,
        full_range: bool,
    },
    Other,
}

#[derive(Debug)]
struct IsoItem {
    id: u32,
    item_type: String,
    name: Option<String>,
}

struct IsoState {
    major_brand: String,
    compatible_brands: Vec<String>,
    minor_version: u32,
    primary_item_id: Option<u32>,
    item_count_hint: Option<u32>,
    infe_count: u32,
    items: Vec<IsoItem>,
    properties: Vec<IsoProperty>,
    ipma: BTreeMap<u32, Vec<u32>>,
    ipma_associations: usize,
    auxiliary_item_ids: BTreeSet<u32>,
    reference_counts: BTreeMap<String, usize>,
    tracks: Vec<IsoTrack>,
    track_count: usize,
    current_track: Option<usize>,
    movie_duration_ms: Option<u64>,
    mdat_count: usize,
    mdat_hasher: Sha256,
    box_count: usize,
    budget: Budget,
    truncated: bool,
}

impl IsoState {
    fn new() -> Self {
        Self {
            major_brand: String::new(),
            compatible_brands: Vec::new(),
            minor_version: 0,
            primary_item_id: None,
            item_count_hint: None,
            infe_count: 0,
            items: Vec::new(),
            properties: Vec::new(),
            ipma: BTreeMap::new(),
            ipma_associations: 0,
            auxiliary_item_ids: BTreeSet::new(),
            reference_counts: BTreeMap::new(),
            tracks: Vec::new(),
            track_count: 0,
            current_track: None,
            movie_duration_ms: None,
            mdat_count: 0,
            mdat_hasher: Sha256::new(),
            box_count: 0,
            budget: Budget::new(),
            truncated: false,
        }
    }
}

fn count_iso_box(state: &mut IsoState) -> Result<(), String> {
    state.box_count = state.box_count.saturating_add(1);
    if state.box_count > MAX_ISOBMFF_BOXES {
        return Err("ISOBMFF box count exceeds parsing limit".to_string());
    }
    Ok(())
}

fn parse_isobmff_image(bytes: &[u8]) -> Result<Value, String> {
    let mut state = IsoState::new();
    parse_iso_range(bytes, 0, bytes.len(), 0, &mut state)?;
    finish_isobmff_image(bytes, state)
}

fn parse_iso_range(
    bytes: &[u8],
    start: usize,
    end: usize,
    depth: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    if depth > MAX_ISOBMFF_DEPTH {
        return Err("ISOBMFF box nesting limit exceeded".to_string());
    }
    let mut offset = start;
    while offset < end {
        count_iso_box(state)?;
        let box_info = read_iso_box(bytes, offset, end, &mut state.budget)?;
        let box_end = box_info.end;
        let payload = box_info.payload;
        match &box_info.typ {
            b"ftyp" => parse_iso_ftyp(bytes, payload, box_end, state)?,
            b"meta" => {
                if box_end.saturating_sub(payload) < 4 {
                    return Err("truncated ISOBMFF meta box".to_string());
                }
                parse_iso_range(bytes, payload + 4, box_end, depth + 1, state)?;
            }
            b"iprp" => parse_iso_range(bytes, payload, box_end, depth + 1, state)?,
            b"ipco" => parse_iso_ipco(bytes, payload, box_end, state)?,
            b"ipma" => parse_iso_ipma(bytes, payload, box_end, state)?,
            b"pitm" => parse_iso_pitm(bytes, payload, box_end, state)?,
            b"iinf" => parse_iso_iinf(bytes, payload, box_end, depth, state)?,
            b"infe" => parse_iso_infe(bytes, payload, box_end, state)?,
            b"iref" => parse_iso_iref(bytes, payload, box_end, state)?,
            b"moov" | b"mdia" | b"minf" | b"stbl" => {
                parse_iso_range(bytes, payload, box_end, depth + 1, state)?;
            }
            b"trak" => {
                state.track_count = state.track_count.saturating_add(1);
                let previous = state.current_track;
                let track_index = if state.tracks.len() < MAX_ISOBMFF_TRACKS {
                    state.tracks.push(IsoTrack::default());
                    Some(state.tracks.len() - 1)
                } else {
                    state.truncated = true;
                    None
                };
                state.current_track = track_index;
                parse_iso_range(bytes, payload, box_end, depth + 1, state)?;
                state.current_track = previous;
            }
            b"tkhd" => parse_iso_tkhd(bytes, payload, box_end, state)?,
            b"mdhd" => parse_iso_mdhd(bytes, payload, box_end, state)?,
            b"hdlr" => parse_iso_hdlr(bytes, payload, box_end, state)?,
            b"stsd" => parse_iso_stsd(bytes, payload, box_end, state)?,
            b"stsz" => parse_iso_stsz(bytes, payload, box_end, state)?,
            b"mvhd" => parse_iso_mvhd(bytes, payload, box_end, state)?,
            b"mdat" => {
                state.mdat_count = state.mdat_count.saturating_add(1);
                state.mdat_hasher.update(&bytes[payload..box_end]);
            }
            _ => {}
        }
        offset = box_end;
    }
    Ok(())
}

fn parse_iso_ftyp(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    if end.saturating_sub(payload) < 8 {
        return Err("truncated ISOBMFF ftyp box".to_string());
    }
    state.major_brand = fourcc_string(slice_at(bytes, payload, 4, "ISOBMFF major brand")?);
    state.minor_version = be_u32_at(bytes, payload + 4, "ISOBMFF minor version")?;
    let mut offset = payload + 8;
    while offset + 4 <= end && state.compatible_brands.len() < MAX_ISOBMFF_BRANDS {
        state.compatible_brands.push(fourcc_string(slice_at(
            bytes,
            offset,
            4,
            "ISOBMFF compatible brand",
        )?));
        offset += 4;
    }
    Ok(())
}

fn parse_iso_pitm(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    if end.saturating_sub(payload) < 6 {
        return Err("truncated ISOBMFF pitm box".to_string());
    }
    let version = bytes[payload];
    let id = if version == 0 {
        u32::from(be_u16_at(bytes, payload + 4, "ISOBMFF pitm item id")?)
    } else {
        if end.saturating_sub(payload) < 8 {
            return Err("truncated ISOBMFF pitm box".to_string());
        }
        be_u32_at(bytes, payload + 4, "ISOBMFF pitm item id")?
    };
    state.primary_item_id = Some(id);
    Ok(())
}

fn parse_iso_iinf(
    bytes: &[u8],
    payload: usize,
    end: usize,
    depth: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    if end.saturating_sub(payload) < 6 {
        return Err("truncated ISOBMFF iinf box".to_string());
    }
    let version = bytes[payload];
    let (count, child_start) = if version == 0 {
        (
            u32::from(be_u16_at(bytes, payload + 4, "ISOBMFF iinf count")?),
            payload + 6,
        )
    } else {
        if end.saturating_sub(payload) < 8 {
            return Err("truncated ISOBMFF iinf box".to_string());
        }
        (
            be_u32_at(bytes, payload + 4, "ISOBMFF iinf count")?,
            payload + 8,
        )
    };
    state.item_count_hint = Some(count);
    parse_iso_range(bytes, child_start, end, depth + 1, state)
}

fn parse_iso_infe(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    if end.saturating_sub(payload) < 4 {
        return Err("truncated ISOBMFF infe box".to_string());
    }
    let version = bytes[payload];
    if version < 2 {
        return Ok(());
    }
    let (id, after_id) = if version == 2 {
        (
            u32::from(be_u16_at(bytes, payload + 4, "ISOBMFF infe item id")?),
            payload + 6,
        )
    } else {
        (
            be_u32_at(bytes, payload + 4, "ISOBMFF infe item id")?,
            payload + 8,
        )
    };
    if end < after_id + 6 {
        return Err("truncated ISOBMFF infe box".to_string());
    }
    let item_type = fourcc_string(slice_at(bytes, after_id + 2, 4, "ISOBMFF infe item type")?);
    let name_start = after_id + 6;
    let name = read_iso_cstring(bytes, name_start, end, "ISOBMFF infe item name")?;
    state.infe_count = state.infe_count.saturating_add(1);
    if state.items.len() < MAX_ISOBMFF_ITEMS {
        state.items.push(IsoItem {
            id,
            item_type,
            name: if name.is_empty() { None } else { Some(name) },
        });
    } else {
        state.truncated = true;
    }
    Ok(())
}

fn read_iso_cstring(
    bytes: &[u8],
    start: usize,
    end: usize,
    context: &str,
) -> Result<String, String> {
    if start >= end {
        return Err(format!("{context}: truncated string"));
    }
    let limit = end.min(start.saturating_add(MAX_ISOBMFF_TEXT));
    let mut cursor = start;
    while cursor < limit && bytes[cursor] != 0 {
        cursor += 1;
    }
    if cursor == limit && (cursor >= end || bytes[cursor] != 0) {
        return Err(format!("{context}: unterminated string"));
    }
    let raw = slice_at(bytes, start, cursor - start, context)?;
    Ok(String::from_utf8_lossy(raw).into_owned())
}

fn parse_iso_ipco(
    bytes: &[u8],
    start: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    let mut offset = start;
    while offset < end {
        count_iso_box(state)?;
        let child = read_iso_box(bytes, offset, end, &mut state.budget)?;
        parse_iso_property(bytes, child.typ, child.payload, child.end, state)?;
        offset = child.end;
    }
    Ok(())
}

fn parse_iso_property(
    bytes: &[u8],
    typ: [u8; 4],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    if state.properties.len() >= MAX_ISOBMFF_PROPERTIES {
        state.truncated = true;
        return Ok(());
    }
    let len = end.saturating_sub(payload);
    let property = match &typ {
        b"ispe" => {
            if len < 12 {
                return Err("truncated ISOBMFF ispe box".to_string());
            }
            let width = be_u32_at(bytes, payload + 4, "ISOBMFF ispe width")?;
            let height = be_u32_at(bytes, payload + 8, "ISOBMFF ispe height")?;
            if width == 0 || height == 0 {
                return Err("invalid ISOBMFF ispe dimensions".to_string());
            }
            IsoProperty::Ispe { width, height }
        }
        b"pixi" => {
            if len < 5 {
                return Err("truncated ISOBMFF pixi box".to_string());
            }
            let channels = usize::from(bytes[payload + 4]);
            if channels == 0 || channels > 32 || len < 5 + channels {
                return Err("invalid ISOBMFF pixi box".to_string());
            }
            let bits = slice_at(bytes, payload + 5, channels, "ISOBMFF pixi bits")?.to_vec();
            IsoProperty::Pixi { bits }
        }
        b"av1C" => {
            if len < 4 {
                return Err("truncated ISOBMFF av1C box".to_string());
            }
            let flags = bytes[payload + 2];
            let high_bitdepth = flags & 0x40 != 0;
            let twelve_bit = flags & 0x20 != 0;
            let monochrome = flags & 0x10 != 0;
            let chroma_x = flags & 0x08 != 0;
            let chroma_y = flags & 0x04 != 0;
            let bit_depth = if high_bitdepth {
                if twelve_bit { 12 } else { 10 }
            } else {
                8
            };
            let chroma = if monochrome {
                "4:0:0".to_string()
            } else {
                match (chroma_x, chroma_y) {
                    (true, true) => "4:2:0",
                    (true, false) => "4:2:2",
                    _ => "4:4:4",
                }
                .to_string()
            };
            IsoProperty::Av1c { bit_depth, chroma }
        }
        b"hvcC" => {
            if len < 16 {
                return Err("truncated ISOBMFF hvcC box".to_string());
            }
            let chroma_format = bytes[payload + 14] & 0x03;
            let chroma = match chroma_format {
                0 => "4:0:0",
                1 => "4:2:0",
                2 => "4:2:2",
                _ => "4:4:4",
            }
            .to_string();
            let bit_depth = 8 + u32::from(bytes[payload + 15] & 0x07);
            IsoProperty::Hvcc { bit_depth, chroma }
        }
        b"irot" => {
            if len < 1 {
                return Err("truncated ISOBMFF irot box".to_string());
            }
            IsoProperty::Irot(bytes[payload] & 0x03)
        }
        b"imir" => {
            if len < 1 {
                return Err("truncated ISOBMFF imir box".to_string());
            }
            IsoProperty::Imir(bytes[payload] & 0x01)
        }
        b"auxC" => {
            if len < 4 {
                return Err("truncated ISOBMFF auxC box".to_string());
            }
            let aux_type = read_iso_cstring(bytes, payload + 4, end, "ISOBMFF auxC type")?;
            IsoProperty::AuxC(aux_type)
        }
        b"colr" => {
            if len < 4 {
                return Err("truncated ISOBMFF colr box".to_string());
            }
            let colour_type = slice_at(bytes, payload, 4, "ISOBMFF colr type")?;
            if colour_type == b"nclx" && len >= 11 {
                IsoProperty::Colr {
                    primaries: be_u16_at(bytes, payload + 4, "ISOBMFF colr primaries")?,
                    transfer: be_u16_at(bytes, payload + 6, "ISOBMFF colr transfer")?,
                    matrix: be_u16_at(bytes, payload + 8, "ISOBMFF colr matrix")?,
                    full_range: bytes[payload + 10] & 0x80 != 0,
                }
            } else {
                IsoProperty::Other
            }
        }
        _ => IsoProperty::Other,
    };
    state.properties.push(property);
    Ok(())
}

fn parse_iso_ipma(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    if end.saturating_sub(payload) < 8 {
        return Err("truncated ISOBMFF ipma box".to_string());
    }
    let version = bytes[payload];
    let flags = u32::from_be_bytes([
        bytes[payload],
        bytes[payload + 1],
        bytes[payload + 2],
        bytes[payload + 3],
    ]) & 0x00ff_ffff;
    let entry_count = be_u32_at(bytes, payload + 4, "ISOBMFF ipma entry count")? as usize;
    if entry_count > MAX_ISOBMFF_ITEMS * 4 {
        return Err("ISOBMFF ipma entry count exceeds parsing limit".to_string());
    }
    let mut cursor = payload + 8;
    for _ in 0..entry_count {
        if cursor >= end {
            return Err("truncated ISOBMFF ipma entry".to_string());
        }
        let item_id = if version < 1 {
            let id = u32::from(be_u16_at(bytes, cursor, "ISOBMFF ipma item id")?);
            cursor += 2;
            id
        } else {
            let id = be_u32_at(bytes, cursor, "ISOBMFF ipma item id")?;
            cursor += 4;
            id
        };
        if cursor >= end {
            return Err("truncated ISOBMFF ipma association count".to_string());
        }
        let count = usize::from(bytes[cursor]);
        cursor += 1;
        let entry = state.ipma.entry(item_id).or_default();
        for _ in 0..count {
            let index = if flags & 1 != 0 {
                let raw = be_u16_at(bytes, cursor, "ISOBMFF ipma association")?;
                cursor += 2;
                u32::from(raw & 0x7fff)
            } else {
                let raw = *bytes
                    .get(cursor)
                    .ok_or_else(|| "truncated ISOBMFF ipma association".to_string())?;
                cursor += 1;
                u32::from(raw & 0x7f)
            };
            if index > 0 {
                state.ipma_associations = state.ipma_associations.saturating_add(1);
                if entry.len() < 64 {
                    entry.push(index);
                } else {
                    state.truncated = true;
                }
            }
        }
    }
    Ok(())
}

fn parse_iso_iref(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    if end.saturating_sub(payload) < 4 {
        return Err("truncated ISOBMFF iref box".to_string());
    }
    let version = bytes[payload];
    let mut offset = payload + 4;
    while offset < end {
        count_iso_box(state)?;
        let child = read_iso_box(bytes, offset, end, &mut state.budget)?;
        let typ = fourcc_string(&child.typ);
        let child_payload = child.payload;
        let child_end = child.end;
        let id_size = if version == 0 { 2usize } else { 4usize };
        if child_end.saturating_sub(child_payload) < 2 * id_size {
            return Err("truncated ISOBMFF reference box".to_string());
        }
        let from_id = if id_size == 2 {
            u32::from(be_u16_at(
                bytes,
                child_payload,
                "ISOBMFF reference from id",
            )?)
        } else {
            be_u32_at(bytes, child_payload, "ISOBMFF reference from id")?
        };
        let count = if id_size == 2 {
            u32::from(be_u16_at(
                bytes,
                child_payload + 2,
                "ISOBMFF reference count",
            )?) as usize
        } else {
            be_u32_at(bytes, child_payload + 4, "ISOBMFF reference count")? as usize
        };
        let mut cursor = child_payload + 2 * id_size;
        let mut stored = 0usize;
        let is_auxl = typ == "auxl";
        if is_auxl && state.auxiliary_item_ids.len() < MAX_ISOBMFF_ITEMS {
            state.auxiliary_item_ids.insert(from_id);
        }
        for _ in 0..count {
            if cursor + id_size > child_end {
                return Err("truncated ISOBMFF reference target".to_string());
            }
            let _to_id = if id_size == 2 {
                u32::from(be_u16_at(bytes, cursor, "ISOBMFF reference to id")?)
            } else {
                be_u32_at(bytes, cursor, "ISOBMFF reference to id")?
            };
            cursor += id_size;
            stored = stored.saturating_add(1);
        }
        let entry = state.reference_counts.entry(typ).or_insert(0);
        *entry = entry.saturating_add(stored);
        offset = child_end;
    }
    Ok(())
}

fn fixed_16_16_to_u32(raw: u32) -> u32 {
    let rounded = (u64::from(raw) + 32_768) >> 16;
    u32::try_from(rounded).unwrap_or(u32::MAX)
}

fn parse_iso_tkhd(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    let Some(track_index) = state.current_track else {
        return Ok(());
    };
    if end.saturating_sub(payload) < 8 {
        return Ok(());
    }
    let width = fixed_16_16_to_u32(be_u32_at(bytes, end - 8, "ISOBMFF tkhd width")?);
    let height = fixed_16_16_to_u32(be_u32_at(bytes, end - 4, "ISOBMFF tkhd height")?);
    if let Some(track) = state.tracks.get_mut(track_index) {
        if width > 0 {
            track.width = Some(width);
        }
        if height > 0 {
            track.height = Some(height);
        }
    }
    Ok(())
}

fn parse_iso_mdhd(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    let Some(track_index) = state.current_track else {
        return Ok(());
    };
    if end.saturating_sub(payload) < 20 {
        return Ok(());
    }
    let version = bytes[payload];
    let (timescale, duration) = if version == 0 {
        (
            be_u32_at(bytes, payload + 12, "ISOBMFF mdhd timescale")?,
            u64::from(be_u32_at(bytes, payload + 16, "ISOBMFF mdhd duration")?),
        )
    } else {
        if end.saturating_sub(payload) < 32 {
            return Ok(());
        }
        (
            be_u32_at(bytes, payload + 20, "ISOBMFF mdhd timescale")?,
            be_u64_at(bytes, payload + 24, "ISOBMFF mdhd duration")?,
        )
    };
    if let Some(track) = state.tracks.get_mut(track_index)
        && let Some(ms) = timescale_to_ms(timescale, duration)
    {
        track.duration_ms = Some(ms);
    }
    Ok(())
}

fn timescale_to_ms(timescale: u32, duration: u64) -> Option<u64> {
    if timescale == 0 {
        return None;
    }
    let duration = if timescale == 1 && duration == u64::from(u32::MAX) {
        return None;
    } else {
        duration
    };
    if duration == 0 {
        return Some(0);
    }
    let ms = (u128::from(duration) * 1000 + u128::from(timescale) / 2) / u128::from(timescale);
    Some(ms.min(u128::from(u64::MAX)) as u64)
}

fn parse_iso_hdlr(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    let Some(track_index) = state.current_track else {
        return Ok(());
    };
    if end.saturating_sub(payload) < 12 {
        return Ok(());
    }
    let handler = fourcc_string(slice_at(bytes, payload + 8, 4, "ISOBMFF hdlr type")?);
    if let Some(track) = state.tracks.get_mut(track_index) {
        track.handler = Some(handler);
    }
    Ok(())
}

fn parse_iso_stsz(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    let Some(track_index) = state.current_track else {
        return Ok(());
    };
    if end.saturating_sub(payload) < 12 {
        return Ok(());
    }
    let sample_count = be_u32_at(bytes, payload + 8, "ISOBMFF stsz sample count")?;
    if let Some(track) = state.tracks.get_mut(track_index) {
        track.sample_count = Some(sample_count);
    }
    Ok(())
}

fn parse_iso_mvhd(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    if end.saturating_sub(payload) < 20 {
        return Ok(());
    }
    let version = bytes[payload];
    let (timescale, duration) = if version == 0 {
        (
            be_u32_at(bytes, payload + 12, "ISOBMFF mvhd timescale")?,
            u64::from(be_u32_at(bytes, payload + 16, "ISOBMFF mvhd duration")?),
        )
    } else {
        if end.saturating_sub(payload) < 32 {
            return Ok(());
        }
        (
            be_u32_at(bytes, payload + 20, "ISOBMFF mvhd timescale")?,
            be_u64_at(bytes, payload + 24, "ISOBMFF mvhd duration")?,
        )
    };
    if let Some(ms) = timescale_to_ms(timescale, duration) {
        state.movie_duration_ms = Some(ms);
    }
    Ok(())
}

fn parse_iso_aux_c(bytes: &[u8], payload: usize, end: usize) -> Result<String, String> {
    if end.saturating_sub(payload) < 4 {
        return Err("truncated ISOBMFF auxC box".to_string());
    }
    read_iso_cstring(bytes, payload + 4, end, "ISOBMFF auxC type")
}

fn parse_iso_stsd(
    bytes: &[u8],
    payload: usize,
    end: usize,
    state: &mut IsoState,
) -> Result<(), String> {
    let Some(track_index) = state.current_track else {
        return Ok(());
    };
    if end.saturating_sub(payload) < 16 {
        return Ok(());
    }
    let entry_count = be_u32_at(bytes, payload + 4, "ISOBMFF stsd entry count")?;
    if entry_count == 0 {
        return Ok(());
    }
    count_iso_box(state)?;
    let entry = read_iso_box(bytes, payload + 8, end, &mut state.budget)?;
    let codec = fourcc_string(&entry.typ);
    if let Some(track) = state.tracks.get_mut(track_index) {
        track.codec = Some(codec);
    }
    // VisualSampleEntry fixed fields occupy 86 bytes including the box header;
    // child boxes (auxC, av1C, hvcC, ...) follow.
    if entry.end.saturating_sub(payload + 8) >= 86 {
        let mut child_offset = payload + 8 + 86;
        let mut steps = 0usize;
        while child_offset + 8 <= entry.end {
            steps += 1;
            if steps > 256 {
                state.truncated = true;
                break;
            }
            count_iso_box(state)?;
            let child = read_iso_box(bytes, child_offset, entry.end, &mut state.budget)?;
            if &child.typ == b"auxC"
                && let Ok(aux_type) = parse_iso_aux_c(bytes, child.payload, child.end)
                && let Some(track) = state.tracks.get_mut(track_index)
            {
                if aux_type.to_ascii_lowercase().contains("alpha") {
                    track.aux_alpha = true;
                }
                track.aux_type = Some(aux_type);
            }
            child_offset = child.end;
        }
    }
    Ok(())
}

fn finish_isobmff_image(bytes: &[u8], mut state: IsoState) -> Result<Value, String> {
    if state.major_brand.is_empty() {
        return Err("ISOBMFF image is missing an ftyp box".to_string());
    }
    let brands: Vec<&[u8]> = std::iter::once(state.major_brand.as_bytes())
        .chain(state.compatible_brands.iter().map(String::as_bytes))
        .collect();
    let format = classify_isobmff_brands(&brands)
        .ok_or_else(|| "ISOBMFF ftyp is not an AVIF/HEIC/HEIF image".to_string())?;
    let sequence_brand = brands.iter().any(|brand| {
        *brand == b"avis".as_slice() || *brand == b"msf1".as_slice() || *brand == b"hevs".as_slice()
    });

    let primary_props: Vec<u32> = state
        .primary_item_id
        .and_then(|id| state.ipma.get(&id).cloned())
        .unwrap_or_default();
    let property_at = |index: u32| -> Option<&IsoProperty> {
        state.properties.get(index.checked_sub(1)? as usize)
    };

    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    for index in &primary_props {
        if let Some(IsoProperty::Ispe {
            width: w,
            height: h,
        }) = property_at(*index)
        {
            width = Some(*w);
            height = Some(*h);
            break;
        }
    }
    if width.is_none() {
        for property in &state.properties {
            if let IsoProperty::Ispe {
                width: w,
                height: h,
            } = property
            {
                width = Some(*w);
                height = Some(*h);
                break;
            }
        }
    }
    if width.is_none() {
        let track = state
            .tracks
            .iter()
            .find(|track| {
                track.handler.as_deref() == Some("vide")
                    && track.width.is_some()
                    && track.height.is_some()
            })
            .or_else(|| {
                state
                    .tracks
                    .iter()
                    .find(|track| track.width.is_some() && track.height.is_some())
            });
        if let Some(track) = track {
            width = track.width;
            height = track.height;
        }
    }
    let width = width.ok_or_else(|| "AVIF/HEIC missing image dimensions".to_string())?;
    let height = height.ok_or_else(|| "AVIF/HEIC missing image dimensions".to_string())?;
    if width == 0 || height == 0 {
        return Err("invalid AVIF/HEIC dimensions".to_string());
    }

    let mut pixel_format: Option<&'static str> = None;
    let mut bit_depth: Option<u32> = None;
    let mut chroma_format: Option<String> = None;
    let mut bits_per_channel: Option<Vec<u8>> = None;
    let mut transforms = Map::new();
    let mut color: Option<Value> = None;
    for index in &primary_props {
        match property_at(*index) {
            Some(IsoProperty::Av1c {
                bit_depth: bd,
                chroma,
            }) => {
                pixel_format = Some("av1");
                bit_depth = Some(*bd);
                chroma_format = Some(chroma.clone());
            }
            Some(IsoProperty::Hvcc {
                bit_depth: bd,
                chroma,
            }) => {
                pixel_format = Some("hevc");
                bit_depth = Some(*bd);
                chroma_format = Some(chroma.clone());
            }
            Some(IsoProperty::Pixi { bits }) => {
                bit_depth = Some(u32::from(*bits.first().unwrap_or(&8)));
                bits_per_channel = Some(bits.clone());
            }
            Some(IsoProperty::Irot(angle)) => {
                transforms.insert(
                    "irot_degrees".to_string(),
                    Value::from(u32::from(*angle) * 90),
                );
            }
            Some(IsoProperty::Imir(axis)) => {
                transforms.insert("imir_axis".to_string(), Value::from(u32::from(*axis)));
            }
            Some(IsoProperty::Colr {
                primaries,
                transfer,
                matrix,
                full_range,
            }) => {
                color = Some(serde_json::json!({
                    "primaries": primaries,
                    "transfer": transfer,
                    "matrix": matrix,
                    "full_range": full_range,
                }));
            }
            _ => {}
        }
    }
    // Fall back to any pixi/av1C/hvcC property if the primary item has no ipma.
    if bit_depth.is_none() || pixel_format.is_none() {
        for property in &state.properties {
            match property {
                IsoProperty::Av1c {
                    bit_depth: bd,
                    chroma,
                } if pixel_format.is_none() => {
                    pixel_format = Some("av1");
                    bit_depth = Some(*bd);
                    chroma_format = Some(chroma.clone());
                }
                IsoProperty::Hvcc {
                    bit_depth: bd,
                    chroma,
                } if pixel_format.is_none() => {
                    pixel_format = Some("hevc");
                    bit_depth = Some(*bd);
                    chroma_format = Some(chroma.clone());
                }
                IsoProperty::Pixi { bits } if bits_per_channel.is_none() && bit_depth.is_none() => {
                    bit_depth = Some(u32::from(*bits.first().unwrap_or(&8)));
                    bits_per_channel = Some(bits.clone());
                }
                _ => {}
            }
        }
    }

    let primary_item_type = state
        .primary_item_id
        .and_then(|id| state.items.iter().find(|item| item.id == id))
        .map(|item| item.item_type.clone())
        .or_else(|| {
            state
                .items
                .iter()
                .find(|item| item.item_type == "av01" || item.item_type == "hvc1")
                .or_else(|| state.items.first())
                .map(|item| item.item_type.clone())
        });
    if pixel_format.is_none() {
        pixel_format = match primary_item_type.as_deref() {
            Some("av01") => Some("av1"),
            Some("hvc1") | Some("hev1") => Some("hevc"),
            _ => state
                .tracks
                .iter()
                .find_map(|track| match track.codec.as_deref() {
                    Some(codec) if codec.starts_with("av01") => Some("av1"),
                    Some(codec) if codec.starts_with("hvc1") || codec.starts_with("hev1") => {
                        Some("hevc")
                    }
                    _ => None,
                }),
        };
    }

    let mut aux_types: Vec<String> = Vec::new();
    for property in &state.properties {
        if let IsoProperty::AuxC(aux_type) = property
            && !aux_types.contains(aux_type)
        {
            aux_types.push(aux_type.clone());
        }
    }
    aux_types.sort();
    let mut auxiliary_item_ids = state.auxiliary_item_ids.clone();
    for (item_id, indices) in &state.ipma {
        for index in indices {
            if let Some(IsoProperty::AuxC(_)) = property_at(*index) {
                if auxiliary_item_ids.len() < MAX_ISOBMFF_ITEMS {
                    auxiliary_item_ids.insert(*item_id);
                }
                break;
            }
        }
    }
    let mut has_alpha = aux_types
        .iter()
        .any(|aux_type| aux_type.to_ascii_lowercase().contains("alpha"));
    let mut auxiliary_tracks = 0usize;
    let mut frame_count_hint: Option<u64> = None;
    let mut track_values: Vec<Value> = Vec::new();
    for track in &state.tracks {
        let is_auxiliary =
            track.handler.as_deref() == Some("auxv") || track.aux_alpha || track.aux_type.is_some();
        if is_auxiliary {
            auxiliary_tracks += 1;
        }
        if track.aux_alpha {
            has_alpha = true;
        }
        if let Some(aux_type) = &track.aux_type
            && !aux_types.contains(aux_type)
        {
            aux_types.push(aux_type.clone());
        }
        let counts_frames = track.handler.as_deref() != Some("auxv");
        if counts_frames
            && let Some(sample_count) = track.sample_count
            && sample_count > 0
        {
            let count = u64::from(sample_count);
            frame_count_hint = Some(frame_count_hint.map_or(count, |current| current.max(count)));
        }
        let mut track_map = Map::new();
        if let Some(handler) = &track.handler {
            track_map.insert("handler".to_string(), Value::String(handler.clone()));
        }
        if let Some(codec) = &track.codec {
            track_map.insert("codec".to_string(), Value::String(codec.clone()));
        }
        if let Some(w) = track.width {
            track_map.insert("width".to_string(), Value::from(w));
        }
        if let Some(h) = track.height {
            track_map.insert("height".to_string(), Value::from(h));
        }
        if let Some(duration_ms) = track.duration_ms {
            track_map.insert("duration_ms".to_string(), Value::from(duration_ms));
        }
        if let Some(sample_count) = track.sample_count {
            track_map.insert("sample_count".to_string(), Value::from(sample_count));
        }
        if is_auxiliary {
            track_map.insert("auxiliary".to_string(), Value::Bool(true));
        }
        if let Some(aux_type) = &track.aux_type {
            track_map.insert("aux_type".to_string(), Value::String(aux_type.clone()));
        }
        if track.aux_alpha {
            track_map.insert("alpha".to_string(), Value::Bool(true));
        }
        track_values.push(Value::Object(track_map));
    }
    aux_types.sort();

    let item_count = state
        .item_count_hint
        .filter(|count| *count > 0)
        .unwrap_or(state.infe_count);
    let animated = sequence_brand || frame_count_hint.unwrap_or(0) > 1;
    let frames = if animated {
        frame_count_hint.unwrap_or(1).max(1)
    } else {
        1
    };
    let duration_ms = state
        .movie_duration_ms
        .or_else(|| state.tracks.iter().find_map(|track| track.duration_ms));
    let payload_sha256 = if state.mdat_count == 0 {
        state.mdat_hasher.update(bytes);
        sha256_hex(&state.mdat_hasher)
    } else {
        sha256_hex(&state.mdat_hasher)
    };

    let mut map = base_image(format, width, height, frames, animated);
    map.insert(
        "brand".to_string(),
        Value::String(state.major_brand.clone()),
    );
    map.insert(
        "minor_version".to_string(),
        Value::from(state.minor_version),
    );
    map.insert(
        "compatible_brands".to_string(),
        Value::Array(
            state
                .compatible_brands
                .iter()
                .map(|brand| Value::String(brand.clone()))
                .collect(),
        ),
    );
    map.insert("has_alpha".to_string(), Value::Bool(has_alpha));
    if let Some(bit_depth) = bit_depth {
        map.insert("bit_depth".to_string(), Value::from(bit_depth));
    }
    if let Some(bits) = bits_per_channel {
        map.insert(
            "bits_per_channel".to_string(),
            Value::Array(bits.into_iter().map(Value::from).collect()),
        );
    }
    if let Some(chroma) = chroma_format {
        map.insert("chroma_format".to_string(), Value::String(chroma));
    }
    if let Some(pixel_format) = pixel_format {
        map.insert(
            "pixel_format".to_string(),
            Value::String(pixel_format.to_string()),
        );
    }
    if let Some(primary_item_type) = primary_item_type {
        map.insert(
            "primary_item_type".to_string(),
            Value::String(primary_item_type),
        );
    }
    if !transforms.is_empty() {
        map.insert("transforms".to_string(), Value::Object(transforms));
    }
    if let Some(color) = color {
        map.insert("color".to_string(), color);
    }
    map.insert("item_count".to_string(), Value::from(item_count));
    map.insert(
        "items".to_string(),
        Value::Array(
            state
                .items
                .iter()
                .map(|item| {
                    let mut item_map = Map::new();
                    item_map.insert("id".to_string(), Value::from(item.id));
                    item_map.insert("type".to_string(), Value::String(item.item_type.clone()));
                    if let Some(name) = &item.name {
                        item_map.insert("name".to_string(), Value::String(name.clone()));
                    }
                    Value::Object(item_map)
                })
                .collect(),
        ),
    );
    map.insert(
        "property_count".to_string(),
        Value::from(state.properties.len()),
    );
    map.insert(
        "ipma_association_count".to_string(),
        Value::from(state.ipma_associations),
    );
    map.insert(
        "auxiliary_items".to_string(),
        Value::from(auxiliary_item_ids.len()),
    );
    map.insert(
        "auxiliary_tracks".to_string(),
        Value::from(auxiliary_tracks),
    );
    if !aux_types.is_empty() {
        map.insert(
            "aux_types".to_string(),
            Value::Array(aux_types.into_iter().map(Value::String).collect()),
        );
    }
    if !state.reference_counts.is_empty() {
        let mut refs = Map::new();
        for (key, value) in &state.reference_counts {
            refs.insert(key.clone(), Value::from(*value));
        }
        map.insert("references".to_string(), Value::Object(refs));
    }
    map.insert("track_count".to_string(), Value::from(state.track_count));
    map.insert("sequence".to_string(), Value::Bool(state.track_count > 0));
    if let Some(duration_ms) = duration_ms {
        map.insert("duration_ms".to_string(), Value::from(duration_ms));
    }
    if let Some(frame_count_hint) = frame_count_hint {
        map.insert(
            "frame_count_hint".to_string(),
            Value::from(frame_count_hint),
        );
    }
    if !track_values.is_empty() {
        map.insert("tracks".to_string(), Value::Array(track_values));
    }
    map.insert("payload_sha256".to_string(), Value::String(payload_sha256));
    if state.truncated {
        map.insert("truncated".to_string(), Value::Bool(true));
    }
    Ok(Value::Object(map))
}

// ---------------------------------------------------------------------------
// Animation frame metadata (GIF / APNG / WebP)
// ---------------------------------------------------------------------------

pub(crate) const MAX_ANIMATION_METADATA_FRAMES: usize = 256;

#[derive(Debug, Clone)]
pub(crate) struct FrameMeta {
    pub width: u32,
    pub height: u32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub duration_ms: u64,
    pub disposal: Option<u32>,
    pub blend: Option<u32>,
    pub transparent: Option<bool>,
    pub digest: String,
}

#[derive(Debug, Clone)]
pub(crate) struct AnimationInfo {
    pub format: &'static str,
    pub width: u32,
    pub height: u32,
    pub frame_count: u64,
    pub animated: bool,
    pub frames: Vec<FrameMeta>,
    pub frames_truncated: bool,
}

fn duration_ratio_to_ms(numerator: u64, denominator: u64) -> u64 {
    if denominator == 0 {
        return 0;
    }
    ((numerator as u128 * 1000 + (denominator as u128) / 2) / denominator as u128) as u64
}

pub(crate) fn inspect_animation(bytes: &[u8]) -> Result<AnimationInfo, String> {
    if bytes.starts_with(PNG_SIGNATURE) {
        return scan_animation_png(bytes);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return scan_animation_gif(bytes);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return scan_animation_webp(bytes);
    }
    Err("unrecognized animation container".to_string())
}

fn file_digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    sha256_hex(&hasher)
}

fn scan_animation_png(bytes: &[u8]) -> Result<AnimationInfo, String> {
    let mut offset = PNG_SIGNATURE.len();
    let mut budget = Budget::new();
    let mut ihdr: Option<(u32, u32)> = None;
    let mut actl: Option<(u32, u32)> = None;
    let mut fctl_count: u64 = 0;
    let mut frames: Vec<FrameMeta> = Vec::new();
    let mut current: Option<(FrameMeta, Sha256)> = None;
    let mut iend = false;

    let finalize = |current: &mut Option<(FrameMeta, Sha256)>, frames: &mut Vec<FrameMeta>| {
        if let Some((mut meta, hasher)) = current.take() {
            meta.digest = sha256_hex(&hasher);
            frames.push(meta);
        }
    };

    while offset < bytes.len() {
        budget.step("APNG frame metadata chunk")?;
        let header = slice_at(bytes, offset, 8, "PNG chunk header")?;
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let chunk_type = [header[4], header[5], header[6], header[7]];
        let data_start = offset
            .checked_add(8)
            .ok_or_else(|| "PNG chunk offset overflow".to_string())?;
        let data_end = data_start
            .checked_add(length)
            .ok_or_else(|| "PNG chunk length overflow".to_string())?;
        let chunk_end = data_end
            .checked_add(4)
            .ok_or_else(|| "PNG chunk length overflow".to_string())?;
        if chunk_end > bytes.len() {
            return Err("truncated PNG chunk".to_string());
        }
        let data = &bytes[data_start..data_end];
        offset = chunk_end;
        match &chunk_type {
            b"IHDR" => {
                if length != 13 || ihdr.is_some() {
                    return Err("invalid PNG IHDR chunk".to_string());
                }
                let width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                let height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                if width == 0 || height == 0 {
                    return Err("invalid PNG dimensions".to_string());
                }
                ihdr = Some((width, height));
            }
            b"acTL" => {
                if length != 8 {
                    return Err("invalid PNG acTL chunk".to_string());
                }
                let num_frames = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                let num_plays = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                actl = Some((num_frames, num_plays));
            }
            b"fcTL" => {
                if length != 26 {
                    return Err("invalid PNG fcTL chunk".to_string());
                }
                finalize(&mut current, &mut frames);
                fctl_count = fctl_count.saturating_add(1);
                if frames.len() < MAX_ANIMATION_METADATA_FRAMES {
                    let frame_width = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                    let frame_height = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
                    let x = u32::from_be_bytes([data[12], data[13], data[14], data[15]]);
                    let y = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
                    let delay_num = u32::from(u16::from_be_bytes([data[20], data[21]]));
                    let delay_den = u32::from(u16::from_be_bytes([data[22], data[23]]));
                    let duration_ms = if delay_den == 0 {
                        u64::from(delay_num) * 10
                    } else {
                        duration_ratio_to_ms(u64::from(delay_num), u64::from(delay_den))
                    };
                    let meta = FrameMeta {
                        width: frame_width,
                        height: frame_height,
                        offset_x: x,
                        offset_y: y,
                        duration_ms,
                        disposal: Some(u32::from(data[24] & 0x03)),
                        blend: Some(u32::from(data[25] & 0x03)),
                        transparent: None,
                        digest: String::new(),
                    };
                    let mut hasher = Sha256::new();
                    hasher.update(b"fcTL");
                    hasher.update(data);
                    current = Some((meta, hasher));
                }
            }
            b"fdAT" | b"IDAT" => {
                if let Some((_, hasher)) = current.as_mut() {
                    hasher.update(chunk_type);
                    hasher.update(data);
                }
            }
            b"IEND" => {
                iend = true;
                break;
            }
            _ => {}
        }
    }
    if !iend {
        return Err("truncated PNG: missing IEND chunk".to_string());
    }
    let (width, height) = ihdr.ok_or_else(|| "PNG missing IHDR chunk".to_string())?;
    let frame_count = match actl {
        Some((num_frames, _)) => {
            if fctl_count != u64::from(num_frames) {
                return Err("APNG frame count does not match acTL".to_string());
            }
            u64::from(num_frames)
        }
        None => 1u64,
    };
    if actl.is_some() {
        finalize(&mut current, &mut frames);
    }
    let animated = actl.is_some() && frame_count > 1;
    if frames.is_empty() && !animated {
        frames.push(FrameMeta {
            width,
            height,
            offset_x: 0,
            offset_y: 0,
            duration_ms: 0,
            disposal: None,
            blend: None,
            transparent: None,
            digest: file_digest(bytes),
        });
    }
    let frames_truncated = frame_count > frames.len() as u64;
    Ok(AnimationInfo {
        format: if actl.is_some() { "apng" } else { "png" },
        width,
        height,
        frame_count,
        animated,
        frames,
        frames_truncated,
    })
}

fn scan_animation_gif(bytes: &[u8]) -> Result<AnimationInfo, String> {
    if bytes.len() < 13 {
        return Err("truncated GIF logical screen descriptor".to_string());
    }
    let width = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let height = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    if width == 0 || height == 0 {
        return Err("invalid GIF logical screen dimensions".to_string());
    }
    let packed = bytes[10];
    let mut offset = 13usize;
    if packed & 0x80 != 0 {
        let table_bytes = 3usize * (2usize << usize::from(packed & 0x07));
        let table_end = offset
            .checked_add(table_bytes)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "truncated GIF global color table".to_string())?;
        offset = table_end;
    }
    let mut budget = Budget::new();
    let mut frames: Vec<FrameMeta> = Vec::new();
    let mut frame_count: u64 = 0;
    let mut terminated = false;
    let mut pending_delay_ms = 0u64;
    let mut pending_disposal = 0u32;
    let mut pending_transparent = false;
    let mut pending_start: Option<usize> = None;

    while offset < bytes.len() {
        budget.step("GIF frame metadata block")?;
        let introducer = bytes[offset];
        let block_start = offset;
        offset += 1;
        match introducer {
            0x2c => {
                let descriptor = slice_at(bytes, offset, 9, "GIF image descriptor")?;
                let left = u32::from(u16::from_le_bytes([descriptor[0], descriptor[1]]));
                let top = u32::from(u16::from_le_bytes([descriptor[2], descriptor[3]]));
                let frame_width = u32::from(u16::from_le_bytes([descriptor[4], descriptor[5]]));
                let frame_height = u32::from(u16::from_le_bytes([descriptor[6], descriptor[7]]));
                if frame_width == 0 || frame_height == 0 {
                    return Err("invalid GIF frame dimensions".to_string());
                }
                let descriptor_packed = descriptor[8];
                offset += 9;
                if descriptor_packed & 0x80 != 0 {
                    let table_bytes = 3usize * (2usize << usize::from(descriptor_packed & 0x07));
                    let table_end = offset
                        .checked_add(table_bytes)
                        .filter(|end| *end <= bytes.len())
                        .ok_or_else(|| "truncated GIF local color table".to_string())?;
                    offset = table_end;
                }
                let min_code_size = *bytes
                    .get(offset)
                    .ok_or_else(|| "truncated GIF image data".to_string())?;
                if min_code_size == 0 || min_code_size > 11 {
                    return Err("invalid GIF LZW minimum code size".to_string());
                }
                offset += 1;
                skip_gif_sub_blocks(bytes, &mut offset, &mut budget)?;
                let frame_start = pending_start.unwrap_or(block_start);
                let digest = if frame_start <= offset && offset <= bytes.len() {
                    let mut hasher = Sha256::new();
                    hasher.update(&bytes[frame_start..offset]);
                    sha256_hex(&hasher)
                } else {
                    String::new()
                };
                if frames.len() < MAX_ANIMATION_METADATA_FRAMES {
                    frames.push(FrameMeta {
                        width: frame_width,
                        height: frame_height,
                        offset_x: left,
                        offset_y: top,
                        duration_ms: pending_delay_ms,
                        disposal: Some(pending_disposal),
                        blend: None,
                        transparent: Some(pending_transparent),
                        digest,
                    });
                }
                frame_count = frame_count.saturating_add(1);
                pending_delay_ms = 0;
                pending_disposal = 0;
                pending_transparent = false;
                pending_start = None;
            }
            0x21 => {
                let label = *bytes
                    .get(offset)
                    .ok_or_else(|| "truncated GIF extension".to_string())?;
                offset += 1;
                match label {
                    0xf9 => {
                        let block_size = *bytes
                            .get(offset)
                            .ok_or_else(|| "truncated GIF graphic control extension".to_string())?;
                        if block_size != 4 {
                            return Err("invalid GIF graphic control extension size".to_string());
                        }
                        offset += 1;
                        let control = slice_at(bytes, offset, 4, "GIF graphic control extension")?;
                        let terminator = *bytes
                            .get(offset + 4)
                            .ok_or_else(|| "truncated GIF graphic control extension".to_string())?;
                        if terminator != 0 {
                            return Err(
                                "GIF graphic control extension missing terminator".to_string()
                            );
                        }
                        offset += 5;
                        pending_delay_ms =
                            u64::from(u16::from_le_bytes([control[1], control[2]])) * 10;
                        pending_disposal = u32::from((control[0] >> 2) & 0x07);
                        pending_transparent = control[0] & 0x01 != 0;
                        pending_start = Some(block_start);
                    }
                    0xff => {
                        let first_size =
                            usize::from(*bytes.get(offset).ok_or_else(|| {
                                "truncated GIF application extension".to_string()
                            })?);
                        offset += 1;
                        slice_at(bytes, offset, first_size, "GIF application extension")?;
                        offset += first_size;
                        if first_size > 0 {
                            loop {
                                budget.step("GIF sub-block")?;
                                let block_size = usize::from(
                                    *bytes
                                        .get(offset)
                                        .ok_or_else(|| "truncated GIF sub-block".to_string())?,
                                );
                                offset += 1;
                                if block_size == 0 {
                                    break;
                                }
                                slice_at(bytes, offset, block_size, "GIF sub-block data")?;
                                offset += block_size;
                            }
                        }
                    }
                    _ => skip_gif_sub_blocks(bytes, &mut offset, &mut budget)?,
                }
            }
            0x3b => {
                terminated = true;
                break;
            }
            other => {
                return Err(format!("invalid GIF block introducer 0x{other:02x}"));
            }
        }
    }
    if !terminated {
        return Err("truncated GIF: missing trailer".to_string());
    }
    if frame_count == 0 {
        return Err("GIF contains no image frames".to_string());
    }
    let frames_truncated = frame_count > frames.len() as u64;
    Ok(AnimationInfo {
        format: "gif",
        width,
        height,
        frame_count,
        animated: frame_count > 1,
        frames,
        frames_truncated,
    })
}

fn scan_animation_webp(bytes: &[u8]) -> Result<AnimationInfo, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err("unrecognized RIFF container".to_string());
    }
    let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if riff_size < 4 {
        return Err("invalid WebP RIFF size".to_string());
    }
    let riff_end = riff_size
        .checked_add(8)
        .ok_or_else(|| "WebP RIFF size overflow".to_string())?;
    if riff_end > bytes.len() {
        return Err("truncated WebP: RIFF size exceeds input".to_string());
    }
    let mut offset = 12usize;
    let mut budget = Budget::new();
    let mut vp8x: Option<(u32, u32, bool)> = None;
    let mut vp8_dims: Option<(u32, u32)> = None;
    let mut vp8l: Option<(u32, u32)> = None;
    let mut anim_loop: Option<u32> = None;
    let mut frames: Vec<FrameMeta> = Vec::new();
    let mut frame_count: u64 = 0;
    while offset < riff_end {
        budget.step("WebP frame metadata chunk")?;
        if riff_end - offset < 8 {
            return Err("truncated WebP chunk header".to_string());
        }
        let fourcc = [
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ];
        let chunk_size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        let data_end = data_start
            .checked_add(chunk_size)
            .ok_or_else(|| "WebP chunk size overflow".to_string())?;
        let padded_end = data_end
            .checked_add(chunk_size & 1)
            .ok_or_else(|| "WebP chunk size overflow".to_string())?;
        if data_end > riff_end || padded_end > riff_end {
            return Err("truncated WebP chunk".to_string());
        }
        let data = &bytes[data_start..data_end];
        match &fourcc {
            b"VP8X" => {
                if data.len() < 10 {
                    return Err("truncated WebP VP8X chunk".to_string());
                }
                let flags = data[0];
                let width = 1 + u24_le(data, 4, "WebP VP8X width")?;
                let height = 1 + u24_le(data, 7, "WebP VP8X height")?;
                vp8x = Some((width, height, flags & 0x02 != 0));
            }
            b"VP8 " => {
                if data.len() >= 10 && data[3] == 0x9d && data[4] == 0x01 && data[5] == 0x2a {
                    let width = u32::from(u16::from_le_bytes([data[6], data[7]]) & 0x3fff);
                    let height = u32::from(u16::from_le_bytes([data[8], data[9]]) & 0x3fff);
                    if width > 0 && height > 0 && vp8_dims.is_none() {
                        vp8_dims = Some((width, height));
                    }
                }
            }
            b"VP8L" => {
                if data.len() >= 5 && data[0] == 0x2f {
                    let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
                    if bits >> 29 == 0 {
                        let width = (bits & 0x3fff) + 1;
                        let height = ((bits >> 14) & 0x3fff) + 1;
                        if vp8l.is_none() {
                            vp8l = Some((width, height));
                        }
                    }
                }
            }
            b"ANIM" => {
                if data.len() >= 6 {
                    anim_loop = Some(u32::from(u16::from_le_bytes([data[4], data[5]])));
                }
            }
            b"ANMF" => {
                if data.len() < 16 {
                    return Err("truncated WebP ANMF frame".to_string());
                }
                let x = u24_le(data, 0, "WebP ANMF x")? * 2;
                let y = u24_le(data, 3, "WebP ANMF y")? * 2;
                let frame_width = u24_le(data, 6, "WebP ANMF width")? + 1;
                let frame_height = u24_le(data, 9, "WebP ANMF height")? + 1;
                let duration_ms = u64::from(u24_le(data, 12, "WebP ANMF duration")?);
                let flags = data[15];
                if frames.len() < MAX_ANIMATION_METADATA_FRAMES {
                    let mut hasher = Sha256::new();
                    hasher.update(b"ANMF");
                    hasher.update(data);
                    frames.push(FrameMeta {
                        width: frame_width,
                        height: frame_height,
                        offset_x: x,
                        offset_y: y,
                        duration_ms,
                        disposal: Some(u32::from(flags & 0x01)),
                        blend: Some(u32::from((flags >> 1) & 0x01)),
                        transparent: None,
                        digest: sha256_hex(&hasher),
                    });
                }
                frame_count = frame_count.saturating_add(1);
            }
            _ => {}
        }
        offset = padded_end;
    }
    let (width, height) = if let Some((w, h, _)) = vp8x {
        (w, h)
    } else if let Some(dims) = vp8_dims {
        dims
    } else if let Some(dims) = vp8l {
        dims
    } else {
        return Err("WebP missing image dimensions".to_string());
    };
    let animation_flag = vp8x.is_some_and(|(_, _, animation)| animation);
    let animated = animation_flag || anim_loop.is_some() || frame_count > 0;
    if !animated {
        frames.push(FrameMeta {
            width,
            height,
            offset_x: 0,
            offset_y: 0,
            duration_ms: 0,
            disposal: None,
            blend: None,
            transparent: None,
            digest: file_digest(bytes),
        });
        frame_count = 1;
    }
    let frames_truncated = frame_count > frames.len() as u64;
    Ok(AnimationInfo {
        format: "webp",
        width,
        height,
        frame_count,
        animated,
        frames,
        frames_truncated,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/diff/image_meta.rs"]
mod tests;
