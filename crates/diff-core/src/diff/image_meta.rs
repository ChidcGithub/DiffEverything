//! Image container metadata inspection.
//!
//! Parses container headers directly instead of decoding pixels so metadata
//! that is normally lost during re-encoding (frame counts, loop counts,
//! animation timing, alpha flags) remains available for semantic diffs.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

const MAX_ITERATIONS: usize = 1_000_000;
const MAX_FRAMES: u64 = 1_000_000;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG_SOF_MARKERS: [u8; 13] = [
    0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf,
];

/// Inspect an image container and return deterministic metadata.
///
/// Supported containers are PNG/APNG, GIF, WebP, JPEG, BMP and TIFF. Only
/// container/header metadata is parsed; pixel payloads are never decoded.
/// Malformed, truncated or unrecognized inputs return an error string.
pub fn inspect_image(bytes: &[u8]) -> Result<Value, String> {
    if bytes.starts_with(PNG_SIGNATURE) {
        return parse_png(bytes);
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

#[cfg(test)]
#[path = "../../tests/unit/diff/image_meta.rs"]
mod tests;
