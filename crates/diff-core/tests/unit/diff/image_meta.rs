//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

// ---------------------------------------------------------------------------
// Builders
// ---------------------------------------------------------------------------

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    // The inspector intentionally bounds-checks but does not validate CRCs.
    out.extend_from_slice(&[0, 0, 0, 0]);
    out
}

fn ihdr_data(width: u32, height: u32, bit_depth: u8, color_type: u8) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.push(bit_depth);
    out.push(color_type);
    out.extend_from_slice(&[0, 0, 0]);
    out
}

fn png_bytes(chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    for chunk in chunks {
        out.extend_from_slice(chunk);
    }
    out
}

fn simple_png(width: u32, height: u32, bit_depth: u8, color_type: u8) -> Vec<u8> {
    png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(width, height, bit_depth, color_type)),
        png_chunk(b"IDAT", &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]),
        png_chunk(b"IEND", &[]),
    ])
}

fn fctl_data(
    sequence: u32,
    width: u32,
    height: u32,
    delay_num: u16,
    delay_den: u16,
    dispose: u8,
    blend: u8,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&sequence.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&delay_num.to_be_bytes());
    out.extend_from_slice(&delay_den.to_be_bytes());
    out.push(dispose);
    out.push(blend);
    assert_eq!(out.len(), 26);
    out
}

fn apng_bytes(second_delay_num: u16, num_plays: u32) -> Vec<u8> {
    let mut actl = Vec::new();
    actl.extend_from_slice(&2u32.to_be_bytes());
    actl.extend_from_slice(&num_plays.to_be_bytes());
    png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(4, 3, 8, 6)),
        png_chunk(b"acTL", &actl),
        png_chunk(b"fcTL", &fctl_data(0, 4, 3, 100, 1000, 0, 0)),
        png_chunk(b"IDAT", &[0x00, 0x01]),
        png_chunk(b"fcTL", &fctl_data(1, 4, 3, second_delay_num, 1000, 0, 0)),
        png_chunk(b"fdAT", &[0x00, 0x00, 0x00, 0x02, 0x00]),
        png_chunk(b"IEND", &[]),
    ])
}

fn gif_gce(delay_cs: u16, transparent: bool, transparent_index: u8) -> Vec<u8> {
    let mut out = vec![0x21, 0xf9, 0x04];
    out.push(if transparent { 0x01 } else { 0x00 });
    out.extend_from_slice(&delay_cs.to_le_bytes());
    out.push(transparent_index);
    out.push(0x00);
    out
}

fn gif_image_descriptor(width: u16, height: u16) -> Vec<u8> {
    let mut out = vec![0x2c];
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.push(0x00);
    out.push(0x02);
    out.extend_from_slice(&[0x01, 0x00, 0x00]);
    out
}

fn gif_netscape(loop_count: u16) -> Vec<u8> {
    let mut out = vec![0x21, 0xff, 0x0b];
    out.extend_from_slice(b"NETSCAPE2.0");
    out.extend_from_slice(&[0x03, 0x01]);
    out.extend_from_slice(&loop_count.to_le_bytes());
    out.push(0x00);
    out
}

fn gif_header(gct_flag: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&5u16.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    // Color resolution 8 bits; optional 4-entry global color table.
    out.push(if gct_flag { 0xf1 } else { 0x71 });
    out.push(0x00);
    out.push(0x00);
    if gct_flag {
        out.extend_from_slice(&[0u8; 12]);
    }
    out
}

fn gif_bytes(frame_delays: &[u16], loop_count: Option<u16>, transparent: bool) -> Vec<u8> {
    let mut out = gif_header(true);
    if let Some(loop_value) = loop_count {
        out.extend_from_slice(&gif_netscape(loop_value));
    }
    for &delay in frame_delays {
        out.extend_from_slice(&gif_gce(delay, transparent, 0));
        out.extend_from_slice(&gif_image_descriptor(2, 2));
    }
    out.push(0x3b);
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

fn webp_bytes(chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut payload = b"WEBP".to_vec();
    for chunk in chunks {
        payload.extend_from_slice(chunk);
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

fn vp8x_data(flags: u8, width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![flags, 0, 0, 0];
    let width_minus_one = width - 1;
    let height_minus_one = height - 1;
    out.extend_from_slice(&[
        width_minus_one as u8,
        (width_minus_one >> 8) as u8,
        (width_minus_one >> 16) as u8,
    ]);
    out.extend_from_slice(&[
        height_minus_one as u8,
        (height_minus_one >> 8) as u8,
        (height_minus_one >> 16) as u8,
    ]);
    out
}

fn anim_data(loop_count: u16) -> Vec<u8> {
    let mut out = vec![0u8; 4];
    out.extend_from_slice(&loop_count.to_le_bytes());
    out
}

fn anmf_data(duration_ms: u32) -> Vec<u8> {
    let mut out = vec![0u8; 12];
    out.push((duration_ms & 0xff) as u8);
    out.push(((duration_ms >> 8) & 0xff) as u8);
    out.push(((duration_ms >> 16) & 0xff) as u8);
    out.push(0x00);
    out
}

fn animated_webp(durations: &[u32], loop_count: u16, alpha: bool) -> Vec<u8> {
    let flags = if alpha { 0x12 } else { 0x02 };
    let mut chunks = vec![
        webp_chunk(b"VP8X", &vp8x_data(flags, 10, 20)),
        webp_chunk(b"ANIM", &anim_data(loop_count)),
    ];
    for &duration in durations {
        chunks.push(webp_chunk(b"ANMF", &anmf_data(duration)));
    }
    webp_bytes(&chunks)
}

fn vp8l_data(width: u32, height: u32, alpha: bool) -> Vec<u8> {
    let mut bits = (width - 1) | ((height - 1) << 14);
    if alpha {
        bits |= 1 << 28;
    }
    let mut out = vec![0x2f];
    out.extend_from_slice(&bits.to_le_bytes());
    out
}

fn vp8_data(width: u16, height: u16) -> Vec<u8> {
    let mut out = vec![0x00, 0x00, 0x00];
    out.extend_from_slice(&[0x9d, 0x01, 0x2a]);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out
}

fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xff, marker];
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn jpeg_sof(marker: u8, width: u16, height: u16, precision: u8) -> Vec<u8> {
    let mut payload = vec![precision];
    payload.extend_from_slice(&height.to_be_bytes());
    payload.extend_from_slice(&width.to_be_bytes());
    payload.push(1);
    payload.extend_from_slice(&[1, 0x11, 0]);
    jpeg_segment(marker, &payload)
}

fn jpeg_bytes(width: u16, height: u16, sof_marker: u8, with_sos: bool, with_eoi: bool) -> Vec<u8> {
    let mut out = vec![0xff, 0xd8];
    out.extend_from_slice(&jpeg_segment(
        0xe0,
        b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x00\x00",
    ));
    out.extend_from_slice(&jpeg_sof(sof_marker, width, height, 8));
    if with_sos {
        out.extend_from_slice(&jpeg_segment(0xda, &[1, 1, 0, 0, 63, 0]));
        out.extend_from_slice(&[0x12, 0x34, 0xff, 0x00]);
    }
    if with_eoi {
        out.extend_from_slice(&[0xff, 0xd9]);
    }
    out
}

fn bmp_file(width: i32, height: i32, bit_depth: u16) -> Vec<u8> {
    let mut out = vec![0u8; 14 + 40];
    out[0..2].copy_from_slice(b"BM");
    out[2..6].copy_from_slice(&54u32.to_le_bytes());
    out[10..14].copy_from_slice(&54u32.to_le_bytes());
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&width.to_le_bytes());
    out[22..26].copy_from_slice(&height.to_le_bytes());
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&bit_depth.to_le_bytes());
    out
}

fn bmp_core(width: u16, height: u16, bit_depth: u16) -> Vec<u8> {
    let mut out = vec![0u8; 14 + 12];
    out[0..2].copy_from_slice(b"BM");
    out[14..18].copy_from_slice(&12u32.to_le_bytes());
    out[18..20].copy_from_slice(&width.to_le_bytes());
    out[20..22].copy_from_slice(&height.to_le_bytes());
    out[22..24].copy_from_slice(&1u16.to_le_bytes());
    out[24..26].copy_from_slice(&bit_depth.to_le_bytes());
    out
}

fn tiff_entry_le(tag: u16, value_type: u16, count: u32, field: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&value_type.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&field);
    out
}

fn tiff_le(width: u16, height: u16, bit_depth: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    let entry_field = |value: u16| -> [u8; 4] {
        let mut field = [0u8; 4];
        field[..2].copy_from_slice(&value.to_le_bytes());
        field
    };
    out.extend_from_slice(&tiff_entry_le(256, 3, 1, entry_field(width)));
    out.extend_from_slice(&tiff_entry_le(257, 3, 1, entry_field(height)));
    out.extend_from_slice(&tiff_entry_le(258, 3, 1, entry_field(bit_depth)));
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

fn tiff_be(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"MM");
    out.extend_from_slice(&42u16.to_be_bytes());
    out.extend_from_slice(&8u32.to_be_bytes());
    out.extend_from_slice(&2u16.to_be_bytes());
    for (tag, value) in [(256u16, width), (257, height)] {
        out.extend_from_slice(&tag.to_be_bytes());
        out.extend_from_slice(&4u16.to_be_bytes());
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&value.to_be_bytes());
    }
    out.extend_from_slice(&0u32.to_be_bytes());
    out
}

fn tiff_le_out_of_line_bits(width: u16, height: u16, bits: &[u16]) -> Vec<u8> {
    let entry_count = 4usize;
    let entries_start = 8usize + 2;
    let bits_offset = entries_start + entry_count * 12 + 4;
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&(entry_count as u16).to_le_bytes());
    let mut width_field = [0u8; 4];
    width_field[..2].copy_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&tiff_entry_le(256, 3, 1, width_field));
    let mut height_field = [0u8; 4];
    height_field[..2].copy_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&tiff_entry_le(257, 3, 1, height_field));
    out.extend_from_slice(&tiff_entry_le(
        258,
        3,
        bits.len() as u32,
        (bits_offset as u32).to_le_bytes(),
    ));
    let mut samples_field = [0u8; 4];
    samples_field[..2].copy_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&tiff_entry_le(262, 3, 1, samples_field));
    out.extend_from_slice(&0u32.to_le_bytes());
    for &value in bits {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// PNG / APNG
// ---------------------------------------------------------------------------

#[test]
fn inspects_still_png() {
    let bytes = simple_png(4, 3, 8, 6);
    let value = inspect_image(&bytes).unwrap();
    assert_eq!(value["format"], "png");
    assert_eq!(value["width"], 4);
    assert_eq!(value["height"], 3);
    assert_eq!(value["bit_depth"], 8);
    assert_eq!(value["color_type"], 6);
    assert_eq!(value["frames"], 1);
    assert_eq!(value["animated"], false);
    assert_eq!(value["has_alpha"], true);
    assert!(value.get("loop_count").is_none());
    assert!(value.get("animation_sha256").is_none());
    assert_eq!(inspect_image(&bytes).unwrap(), value);
}

#[test]
fn png_alpha_follows_color_type_and_trns() {
    let gray = simple_png(2, 2, 8, 0);
    let value = inspect_image(&gray).unwrap();
    assert_eq!(value["color_type"], 0);
    assert_eq!(value["has_alpha"], false);

    let palette = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 4, 3)),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[]),
    ]);
    assert_eq!(inspect_image(&palette).unwrap()["has_alpha"], false);

    let palette_trns = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 4, 3)),
        png_chunk(b"tRNS", &[0x00]),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[]),
    ]);
    let value = inspect_image(&palette_trns).unwrap();
    assert_eq!(value["bit_depth"], 4);
    assert_eq!(value["color_type"], 3);
    assert_eq!(value["has_alpha"], true);
}

#[test]
fn inspects_apng_and_hashes_animation_controls() {
    let bytes = apng_bytes(200, 0);
    let value = inspect_image(&bytes).unwrap();
    assert_eq!(value["format"], "apng");
    assert_eq!(value["width"], 4);
    assert_eq!(value["height"], 3);
    assert_eq!(value["bit_depth"], 8);
    assert_eq!(value["color_type"], 6);
    assert_eq!(value["frames"], 2);
    assert_eq!(value["animated"], true);
    assert_eq!(value["loop_count"], 0);
    assert_eq!(value["has_alpha"], true);
    let hash = value["animation_sha256"].as_str().expect("hash");
    assert_eq!(hash.len(), 64);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));

    let changed_delay = inspect_image(&apng_bytes(500, 0)).unwrap();
    assert_eq!(changed_delay["frames"], 2);
    assert_eq!(changed_delay["loop_count"], 0);
    assert_ne!(changed_delay["animation_sha256"], value["animation_sha256"]);

    let changed_loop = inspect_image(&apng_bytes(200, 3)).unwrap();
    assert_eq!(changed_loop["loop_count"], 3);
    assert_ne!(changed_loop["animation_sha256"], value["animation_sha256"]);
    assert_eq!(inspect_image(&bytes).unwrap(), value);
}

#[test]
fn png_rejects_malformed_structures() {
    let base = simple_png(2, 2, 8, 6);
    assert!(inspect_image(&base[..base.len() - 1]).is_err());
    assert!(inspect_image(&base[..8]).is_err());

    let no_iend = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"IDAT", &[0x00]),
    ]);
    assert!(inspect_image(&no_iend).is_err());

    let no_idat = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_image(&no_idat).is_err());

    let ihdr_not_first = png_bytes(&[
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_image(&ihdr_not_first).is_err());

    let bad_ihdr_length = png_bytes(&[
        png_chunk(b"IHDR", &[0u8; 12]),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_image(&bad_ihdr_length).is_err());

    assert!(inspect_image(&simple_png(0, 2, 8, 6)).is_err());
    assert!(inspect_image(&simple_png(2, 0, 8, 6)).is_err());
    assert!(inspect_image(&simple_png(2, 2, 3, 6)).is_err());
    assert!(inspect_image(&simple_png(2, 2, 8, 5)).is_err());

    let bad_interlace = png_bytes(&[
        png_chunk(b"IHDR", &{
            let mut data = ihdr_data(2, 2, 8, 6);
            data[12] = 2;
            data
        }),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_image(&bad_interlace).is_err());

    let mut truncated_chunk = PNG_SIGNATURE.to_vec();
    truncated_chunk.extend_from_slice(&100u32.to_be_bytes());
    truncated_chunk.extend_from_slice(b"IDAT");
    truncated_chunk.extend_from_slice(&[1, 2, 3]);
    assert!(inspect_image(&truncated_chunk).is_err());

    let invalid_chunk_type = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"12!4", &[]),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_image(&invalid_chunk_type).is_err());

    let non_empty_iend = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[0x00]),
    ]);
    assert!(inspect_image(&non_empty_iend).is_err());

    // APNG frame-control validation.
    let mut actl_two = Vec::new();
    actl_two.extend_from_slice(&2u32.to_be_bytes());
    actl_two.extend_from_slice(&0u32.to_be_bytes());
    let mismatched = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"acTL", &actl_two),
        png_chunk(b"fcTL", &fctl_data(0, 2, 2, 10, 100, 0, 0)),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_image(&mismatched).is_err());

    let actl_after_idat = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"acTL", &actl_two),
        png_chunk(b"fcTL", &fctl_data(0, 2, 2, 10, 100, 0, 0)),
        png_chunk(b"fcTL", &fctl_data(1, 2, 2, 10, 100, 0, 0)),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_image(&actl_after_idat).is_err());

    let fctl_before_actl = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"fcTL", &fctl_data(0, 2, 2, 10, 100, 0, 0)),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_image(&fctl_before_actl).is_err());

    let zero_frame = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"acTL", &{
            let mut data = Vec::new();
            data.extend_from_slice(&1u32.to_be_bytes());
            data.extend_from_slice(&0u32.to_be_bytes());
            data
        }),
        png_chunk(b"fcTL", &fctl_data(0, 0, 2, 10, 100, 0, 0)),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_image(&zero_frame).is_err());

    let zero_frames_actl = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"acTL", &[0u8; 8]),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_image(&zero_frames_actl).is_err());
}

// ---------------------------------------------------------------------------
// GIF
// ---------------------------------------------------------------------------

#[test]
fn inspects_gif_animation_and_timing_hash() {
    let bytes = gif_bytes(&[10, 20], Some(3), true);
    let value = inspect_image(&bytes).unwrap();
    assert_eq!(value["format"], "gif");
    assert_eq!(value["width"], 5);
    assert_eq!(value["height"], 4);
    assert_eq!(value["frames"], 2);
    assert_eq!(value["animated"], true);
    assert_eq!(value["loop_count"], 3);
    assert_eq!(value["bit_depth"], 8);
    assert_eq!(value["color_type"], "indexed");
    assert_eq!(value["has_alpha"], true);
    let hash = value["animation_sha256"].as_str().expect("hash");
    assert_eq!(hash.len(), 64);

    let changed_delay = inspect_image(&gif_bytes(&[10, 40], Some(3), true)).unwrap();
    assert_eq!(changed_delay["frames"], 2);
    assert_ne!(changed_delay["animation_sha256"], value["animation_sha256"]);

    let changed_loop = inspect_image(&gif_bytes(&[10, 20], Some(0), true)).unwrap();
    assert_eq!(changed_loop["loop_count"], 0);
    assert_ne!(changed_loop["animation_sha256"], value["animation_sha256"]);

    let opaque = inspect_image(&gif_bytes(&[10, 20], Some(3), false)).unwrap();
    assert_eq!(opaque["has_alpha"], false);
    assert_ne!(opaque["animation_sha256"], value["animation_sha256"]);
    assert_eq!(inspect_image(&bytes).unwrap(), value);
}

#[test]
fn inspects_still_gif() {
    let bytes = gif_bytes(&[15], None, false);
    let value = inspect_image(&bytes).unwrap();
    assert_eq!(value["format"], "gif");
    assert_eq!(value["frames"], 1);
    assert_eq!(value["animated"], false);
    assert_eq!(value["has_alpha"], false);
    assert_eq!(value["bit_depth"], 8);
    assert!(value.get("loop_count").is_none());
    assert!(value.get("animation_sha256").is_none());

    let gif87 = {
        let mut bytes = gif_bytes(&[15], None, false);
        bytes[..6].copy_from_slice(b"GIF87a");
        bytes
    };
    let value = inspect_image(&gif87).unwrap();
    assert_eq!(value["format"], "gif");
    assert_eq!(value["frames"], 1);
}

#[test]
fn gif_rejects_malformed_structures() {
    assert!(inspect_image(b"GIF89a").is_err());
    assert!(inspect_image(b"GIF88a\x01\x00\x01\x00\x00\x00\x00").is_err());

    // Global color table flag set but table bytes missing.
    let mut missing_gct = b"GIF89a".to_vec();
    missing_gct.extend_from_slice(&2u16.to_le_bytes());
    missing_gct.extend_from_slice(&2u16.to_le_bytes());
    missing_gct.extend_from_slice(&[0x80, 0x00, 0x00]);
    assert!(inspect_image(&missing_gct).is_err());

    let mut zero_screen = gif_bytes(&[10], None, false);
    zero_screen[6..8].copy_from_slice(&0u16.to_le_bytes());
    assert!(inspect_image(&zero_screen).is_err());

    let mut missing_trailer = gif_bytes(&[10], None, false);
    missing_trailer.pop();
    assert!(inspect_image(&missing_trailer).is_err());

    let mut no_frames = gif_header(true);
    no_frames.push(0x3b);
    assert!(inspect_image(&no_frames).is_err());

    let mut bad_introducer = gif_header(false);
    bad_introducer.push(0x99);
    bad_introducer.push(0x3b);
    assert!(inspect_image(&bad_introducer).is_err());

    let mut bad_gce = gif_header(false);
    bad_gce.extend_from_slice(&[0x21, 0xf9, 0x03, 0x00, 0x00, 0x00]);
    assert!(inspect_image(&bad_gce).is_err());

    let mut truncated_extension = gif_header(false);
    truncated_extension.push(0x21);
    assert!(inspect_image(&truncated_extension).is_err());

    let mut truncated_sub_block = gif_header(false);
    truncated_sub_block.push(0x2c);
    truncated_sub_block.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0, 0x00]);
    truncated_sub_block.push(0x02);
    truncated_sub_block.extend_from_slice(&[0x05, 0x01, 0x02]);
    assert!(inspect_image(&truncated_sub_block).is_err());

    let mut zero_frame = gif_header(false);
    zero_frame.push(0x2c);
    zero_frame.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 0, 0x00]);
    zero_frame.push(0x02);
    zero_frame.extend_from_slice(&[0x01, 0x00, 0x00, 0x3b]);
    assert!(inspect_image(&zero_frame).is_err());

    let mut bad_lzw = gif_header(false);
    bad_lzw.push(0x2c);
    bad_lzw.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0, 0x00]);
    bad_lzw.extend_from_slice(&[0x00, 0x00, 0x3b]);
    assert!(inspect_image(&bad_lzw).is_err());

    let mut local_table_truncated = gif_header(false);
    local_table_truncated.push(0x2c);
    local_table_truncated.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0, 0x80]);
    local_table_truncated.extend_from_slice(&[0u8; 3]);
    assert!(inspect_image(&local_table_truncated).is_err());
}

// ---------------------------------------------------------------------------
// WebP
// ---------------------------------------------------------------------------

#[test]
fn inspects_animated_webp() {
    let bytes = animated_webp(&[100, 200], 7, true);
    let value = inspect_image(&bytes).unwrap();
    assert_eq!(value["format"], "webp");
    assert_eq!(value["width"], 10);
    assert_eq!(value["height"], 20);
    assert_eq!(value["frames"], 2);
    assert_eq!(value["animated"], true);
    assert_eq!(value["loop_count"], 7);
    assert_eq!(value["has_alpha"], true);
    let hash = value["animation_sha256"].as_str().expect("hash");
    assert_eq!(hash.len(), 64);

    let changed_duration = inspect_image(&animated_webp(&[100, 300], 7, true)).unwrap();
    assert_eq!(changed_duration["frames"], 2);
    assert_ne!(
        changed_duration["animation_sha256"],
        value["animation_sha256"]
    );

    let changed_loop = inspect_image(&animated_webp(&[100, 200], 0, true)).unwrap();
    assert_eq!(changed_loop["loop_count"], 0);
    assert_ne!(changed_loop["animation_sha256"], value["animation_sha256"]);

    let opaque = inspect_image(&animated_webp(&[100, 200], 7, false)).unwrap();
    assert_eq!(opaque["has_alpha"], false);
    assert_eq!(opaque["frames"], 2);
    assert_eq!(inspect_image(&bytes).unwrap(), value);
}

#[test]
fn inspects_still_webp_variants() {
    let with_vp8x = webp_bytes(&[
        webp_chunk(b"VP8X", &vp8x_data(0x00, 6, 8)),
        webp_chunk(b"VP8L", &vp8l_data(6, 8, true)),
    ]);
    let value = inspect_image(&with_vp8x).unwrap();
    assert_eq!(value["format"], "webp");
    assert_eq!(value["width"], 6);
    assert_eq!(value["height"], 8);
    assert_eq!(value["frames"], 1);
    assert_eq!(value["animated"], false);
    // VP8X flags are authoritative when present.
    assert_eq!(value["has_alpha"], false);
    assert!(value.get("loop_count").is_none());
    assert!(value.get("animation_sha256").is_none());

    let lossless_only = webp_bytes(&[webp_chunk(b"VP8L", &vp8l_data(5, 7, true))]);
    let value = inspect_image(&lossless_only).unwrap();
    assert_eq!(value["width"], 5);
    assert_eq!(value["height"], 7);
    assert_eq!(value["has_alpha"], true);
    assert_eq!(value["frames"], 1);
    assert_eq!(value["animated"], false);

    let lossy_only = webp_bytes(&[webp_chunk(b"VP8 ", &vp8_data(320, 240))]);
    let value = inspect_image(&lossy_only).unwrap();
    assert_eq!(value["width"], 320);
    assert_eq!(value["height"], 240);
    assert_eq!(value["has_alpha"], false);
    assert_eq!(value["frames"], 1);
    assert_eq!(value["animated"], false);

    let with_alpha_vp8x = webp_bytes(&[webp_chunk(b"VP8X", &vp8x_data(0x10, 1, 1))]);
    let value = inspect_image(&with_alpha_vp8x).unwrap();
    assert_eq!(value["width"], 1);
    assert_eq!(value["height"], 1);
    assert_eq!(value["has_alpha"], true);
}

#[test]
fn webp_rejects_malformed_structures() {
    assert!(inspect_image(b"RIFF").is_err());
    assert!(inspect_image(b"RIFF\x00\x00\x00\x00WEBP").is_err());
    assert!(inspect_image(b"RIFF\x04\x00\x00\x00WAVE").is_err());

    let mut bad_riff_size = animated_webp(&[100], 0, false);
    bad_riff_size[4..8].copy_from_slice(&100_000u32.to_le_bytes());
    assert!(inspect_image(&bad_riff_size).is_err());

    let truncated_vp8x = webp_bytes(&[webp_chunk(b"VP8X", &[0u8; 4])]);
    assert!(inspect_image(&truncated_vp8x).is_err());

    // Chunk header declares more payload bytes than the RIFF container holds.
    let mut truncated_payload = b"RIFF".to_vec();
    truncated_payload.extend_from_slice(&16u32.to_le_bytes());
    truncated_payload.extend_from_slice(b"WEBP");
    truncated_payload.extend_from_slice(b"VP8X");
    truncated_payload.extend_from_slice(&10u32.to_le_bytes());
    truncated_payload.extend_from_slice(&[0u8; 4]);
    assert!(inspect_image(&truncated_payload).is_err());

    // Odd-sized chunk missing its RIFF padding byte.
    let mut missing_padding = b"RIFF".to_vec();
    let payload_len = 4 + 8 + 1; // "WEBP" + "VP8X" header + 1 data byte
    missing_padding.extend_from_slice(&(payload_len as u32).to_le_bytes());
    missing_padding.extend_from_slice(b"WEBP");
    missing_padding.extend_from_slice(b"VP8X");
    missing_padding.extend_from_slice(&1u32.to_le_bytes());
    missing_padding.push(0x00);
    assert!(inspect_image(&missing_padding).is_err());

    let flagged_but_empty = webp_bytes(&[webp_chunk(b"VP8X", &vp8x_data(0x02, 10, 20))]);
    assert!(inspect_image(&flagged_but_empty).is_err());

    let anim_without_frames = animated_webp(&[], 0, false);
    assert!(inspect_image(&anim_without_frames).is_err());

    let truncated_anmf = webp_bytes(&[
        webp_chunk(b"VP8X", &vp8x_data(0x02, 10, 20)),
        webp_chunk(b"ANIM", &anim_data(0)),
        webp_chunk(b"ANMF", &[0u8; 10]),
    ]);
    assert!(inspect_image(&truncated_anmf).is_err());

    let anim_without_vp8x = webp_bytes(&[
        webp_chunk(b"VP8L", &vp8l_data(5, 5, false)),
        webp_chunk(b"ANIM", &anim_data(0)),
        webp_chunk(b"ANMF", &anmf_data(100)),
    ]);
    assert!(inspect_image(&anim_without_vp8x).is_err());

    let duplicate_vp8x = webp_bytes(&[
        webp_chunk(b"VP8X", &vp8x_data(0, 5, 5)),
        webp_chunk(b"VP8X", &vp8x_data(0, 5, 5)),
    ]);
    assert!(inspect_image(&duplicate_vp8x).is_err());

    let bad_vp8l = webp_bytes(&[webp_chunk(b"VP8L", &[0x00, 0, 0, 0, 0])]);
    assert!(inspect_image(&bad_vp8l).is_err());

    let mut bad_vp8l_version = vp8l_data(5, 5, false);
    bad_vp8l_version[4] |= 0x20;
    let bad_vp8l_version = webp_bytes(&[webp_chunk(b"VP8L", &bad_vp8l_version)]);
    assert!(inspect_image(&bad_vp8l_version).is_err());

    let bad_vp8_start = webp_bytes(&[webp_chunk(
        b"VP8 ",
        &[0x00, 0x00, 0x00, 0x00, 0x01, 0x2a, 10, 0, 10, 0],
    )]);
    assert!(inspect_image(&bad_vp8_start).is_err());

    let mut non_keyframe_vp8 = vp8_data(10, 10);
    non_keyframe_vp8[0] |= 0x01;
    let non_keyframe_vp8 = webp_bytes(&[webp_chunk(b"VP8 ", &non_keyframe_vp8)]);
    assert!(inspect_image(&non_keyframe_vp8).is_err());

    let truncated_vp8 = webp_bytes(&[webp_chunk(b"VP8 ", &[0u8; 6])]);
    assert!(inspect_image(&truncated_vp8).is_err());

    let truncated_vp8l = webp_bytes(&[webp_chunk(b"VP8L", &[0x2f, 0, 0])]);
    assert!(inspect_image(&truncated_vp8l).is_err());

    let short_anim = webp_bytes(&[
        webp_chunk(b"VP8X", &vp8x_data(0x02, 5, 5)),
        webp_chunk(b"ANIM", &[0u8; 4]),
    ]);
    assert!(inspect_image(&short_anim).is_err());

    let missing_dimensions = webp_bytes(&[webp_chunk(b"JUNK", &[0u8; 4])]);
    assert!(inspect_image(&missing_dimensions).is_err());
}

// ---------------------------------------------------------------------------
// JPEG
// ---------------------------------------------------------------------------

#[test]
fn inspects_jpeg_sof_markers() {
    let with_sos = inspect_image(&jpeg_bytes(640, 480, 0xc0, true, false)).unwrap();
    assert_eq!(with_sos["format"], "jpeg");
    assert_eq!(with_sos["width"], 640);
    assert_eq!(with_sos["height"], 480);
    assert_eq!(with_sos["bit_depth"], 8);
    assert_eq!(with_sos["frames"], 1);
    assert_eq!(with_sos["animated"], false);
    assert!(with_sos.get("has_alpha").is_none());
    assert!(with_sos.get("animation_sha256").is_none());

    let progressive = inspect_image(&jpeg_bytes(32, 16, 0xc2, false, true)).unwrap();
    assert_eq!(progressive["width"], 32);
    assert_eq!(progressive["height"], 16);
    assert_eq!(progressive["format"], "jpeg");

    let extended = inspect_image(&jpeg_bytes(8, 9, 0xc1, true, true)).unwrap();
    assert_eq!(extended["width"], 8);
    assert_eq!(extended["height"], 9);

    // A restart marker without a payload before the SOF must be skipped.
    let mut with_restart = vec![0xff, 0xd8, 0xff, 0xd0];
    with_restart.extend_from_slice(&jpeg_sof(0xc0, 12, 34, 12));
    with_restart.extend_from_slice(&[0xff, 0xd9]);
    let value = inspect_image(&with_restart).unwrap();
    assert_eq!(value["width"], 12);
    assert_eq!(value["height"], 34);
    assert_eq!(value["bit_depth"], 12);
}

#[test]
fn jpeg_rejects_malformed_structures() {
    assert!(inspect_image(&[0xff, 0xd8]).is_err());
    assert!(inspect_image(&[0xff, 0xd8, 0x00]).is_err());
    assert!(inspect_image(&[0xff, 0xd8, 0xff]).is_err());
    assert!(inspect_image(&[0xff, 0xd8, 0xff, 0x00]).is_err());
    assert!(inspect_image(&[0xff, 0xd8, 0xff, 0xd8]).is_err());

    let mut bad_length = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x01];
    bad_length.push(0x00);
    assert!(inspect_image(&bad_length).is_err());

    let mut truncated_segment = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
    truncated_segment.push(0x00);
    assert!(inspect_image(&truncated_segment).is_err());

    let mut sos_before_sof = vec![0xff, 0xd8];
    sos_before_sof.extend_from_slice(&jpeg_segment(0xda, &[1, 1, 0, 0, 63, 0]));
    assert!(inspect_image(&sos_before_sof).is_err());

    let mut truncated_sof = vec![0xff, 0xd8];
    truncated_sof.extend_from_slice(&jpeg_segment(0xc0, &[8, 0, 1, 0, 1]));
    assert!(inspect_image(&truncated_sof).is_err());

    assert!(inspect_image(&jpeg_bytes(0, 10, 0xc0, true, false)).is_err());
    assert!(inspect_image(&jpeg_bytes(10, 0, 0xc0, true, false)).is_err());

    let mut no_terminal_marker = vec![0xff, 0xd8];
    no_terminal_marker.extend_from_slice(&jpeg_sof(0xc0, 10, 10, 8));
    assert!(inspect_image(&no_terminal_marker).is_err());

    let mut missing_eoi_or_sos = vec![0xff, 0xd8];
    missing_eoi_or_sos.extend_from_slice(&jpeg_sof(0xc0, 10, 10, 8));
    missing_eoi_or_sos.extend_from_slice(&jpeg_segment(0xe0, b"tail"));
    assert!(inspect_image(&missing_eoi_or_sos).is_err());

    let mut zero_components = jpeg_sof(0xc0, 10, 10, 8);
    // SOF payload starts at marker(2) + length(2) + precision(1) + height(2) + width(2).
    zero_components[9] = 0;
    let mut zero_components_file = vec![0xff, 0xd8];
    zero_components_file.extend_from_slice(&zero_components);
    zero_components_file.extend_from_slice(&[0xff, 0xd9]);
    assert!(inspect_image(&zero_components_file).is_err());
}

// ---------------------------------------------------------------------------
// BMP
// ---------------------------------------------------------------------------

#[test]
fn inspects_bmp_headers() {
    let value = inspect_image(&bmp_file(12, 5, 24)).unwrap();
    assert_eq!(value["format"], "bmp");
    assert_eq!(value["width"], 12);
    assert_eq!(value["height"], 5);
    assert_eq!(value["bit_depth"], 24);
    assert_eq!(value["frames"], 1);
    assert_eq!(value["animated"], false);
    assert!(value.get("animation_sha256").is_none());

    let top_down = inspect_image(&bmp_file(7, -9, 32)).unwrap();
    assert_eq!(top_down["width"], 7);
    assert_eq!(top_down["height"], 9);
    assert_eq!(top_down["bit_depth"], 32);

    let core = inspect_image(&bmp_core(3, 4, 8)).unwrap();
    assert_eq!(core["format"], "bmp");
    assert_eq!(core["width"], 3);
    assert_eq!(core["height"], 4);
    assert_eq!(core["bit_depth"], 8);
}

#[test]
fn bmp_rejects_malformed_structures() {
    assert!(inspect_image(b"BM").is_err());
    assert!(inspect_image(&bmp_file(5, 5, 24)[..30]).is_err());
    assert!(inspect_image(&bmp_core(5, 5, 8)[..20]).is_err());
    assert!(inspect_image(&bmp_file(0, 5, 24)).is_err());
    assert!(inspect_image(&bmp_file(-4, 5, 24)).is_err());
    assert!(inspect_image(&bmp_file(5, 0, 24)).is_err());
    assert!(inspect_image(&bmp_file(5, i32::MIN, 24)).is_err());
    assert!(inspect_image(&bmp_file(5, 5, 7)).is_err());
    assert!(inspect_image(&bmp_core(0, 5, 8)).is_err());

    let mut bad_dib_size = bmp_file(5, 5, 24);
    bad_dib_size[14..18].copy_from_slice(&99u32.to_le_bytes());
    assert!(inspect_image(&bad_dib_size).is_err());

    let mut bad_magic = bmp_file(5, 5, 24);
    bad_magic[0..2].copy_from_slice(b"BX");
    assert!(inspect_image(&bad_magic).is_err());
}

// ---------------------------------------------------------------------------
// TIFF
// ---------------------------------------------------------------------------

#[test]
fn inspects_tiff_variants() {
    let little = inspect_image(&tiff_le(640, 480, 8)).unwrap();
    assert_eq!(little["format"], "tiff");
    assert_eq!(little["width"], 640);
    assert_eq!(little["height"], 480);
    assert_eq!(little["bit_depth"], 8);
    assert_eq!(little["frames"], 1);
    assert_eq!(little["animated"], false);
    assert!(little.get("animation_sha256").is_none());

    let big = inspect_image(&tiff_be(1024, 768)).unwrap();
    assert_eq!(big["format"], "tiff");
    assert_eq!(big["width"], 1024);
    assert_eq!(big["height"], 768);
    assert!(big.get("bit_depth").is_none());

    let uniform_bits = inspect_image(&tiff_le_out_of_line_bits(100, 50, &[8, 8, 8])).unwrap();
    assert_eq!(uniform_bits["width"], 100);
    assert_eq!(uniform_bits["height"], 50);
    assert_eq!(uniform_bits["bit_depth"], 8);

    let mixed_bits = inspect_image(&tiff_le_out_of_line_bits(100, 50, &[8, 8, 16])).unwrap();
    assert_eq!(mixed_bits["width"], 100);
    assert_eq!(mixed_bits["height"], 50);
    assert!(mixed_bits.get("bit_depth").is_none());
}

#[test]
fn tiff_rejects_malformed_structures() {
    assert!(inspect_image(b"II*\0").is_err());
    assert!(inspect_image(b"MM\0*").is_err());

    let mut bad_ifd_offset = tiff_le(10, 10, 8);
    bad_ifd_offset[4..8].copy_from_slice(&4u32.to_le_bytes());
    assert!(inspect_image(&bad_ifd_offset).is_err());

    let mut far_ifd_offset = tiff_le(10, 10, 8);
    far_ifd_offset[4..8].copy_from_slice(&10_000u32.to_le_bytes());
    assert!(inspect_image(&far_ifd_offset).is_err());

    assert!(inspect_image(&tiff_le(10, 10, 8)[..20]).is_err());

    let mut missing_height = tiff_le(10, 10, 8);
    // Second IFD entry tag starts at 8 + 2 + 12 = 22.
    missing_height[22..24].copy_from_slice(&300u16.to_le_bytes());
    assert!(inspect_image(&missing_height).is_err());

    let mut bad_width_type = tiff_le(10, 10, 8);
    // First entry type starts at 8 + 2 + 2 = 12.
    bad_width_type[12..14].copy_from_slice(&5u16.to_le_bytes());
    assert!(inspect_image(&bad_width_type).is_err());

    let mut zero_count = tiff_le(10, 10, 8);
    // First entry count starts at 8 + 2 + 4 = 14.
    zero_count[14..18].copy_from_slice(&0u32.to_le_bytes());
    assert!(inspect_image(&zero_count).is_err());

    let mut zero_width = tiff_le(10, 10, 8);
    zero_width[18..20].copy_from_slice(&0u16.to_le_bytes());
    assert!(inspect_image(&zero_width).is_err());

    let mut empty_ifd = Vec::new();
    empty_ifd.extend_from_slice(b"II");
    empty_ifd.extend_from_slice(&42u16.to_le_bytes());
    empty_ifd.extend_from_slice(&8u32.to_le_bytes());
    empty_ifd.extend_from_slice(&0u16.to_le_bytes());
    empty_ifd.extend_from_slice(&0u32.to_le_bytes());
    assert!(inspect_image(&empty_ifd).is_err());

    let mut bits_out_of_range = tiff_le_out_of_line_bits(10, 10, &[8, 8, 8]);
    // BitsPerSample entry is the third entry: 10 + 24 = 34, value field at 42..46.
    bits_out_of_range[42..46].copy_from_slice(&9999u32.to_le_bytes());
    assert!(inspect_image(&bits_out_of_range).is_err());

    let mut bad_bits_count = tiff_le(10, 10, 8);
    // Third entry at 10 + 24 = 34, count field at 38..42.
    bad_bits_count[38..42].copy_from_slice(&0u32.to_le_bytes());
    assert!(inspect_image(&bad_bits_count).is_err());

    let mut bad_bits_type = tiff_le(10, 10, 8);
    // Third entry type at 36..38.
    bad_bits_type[36..38].copy_from_slice(&5u16.to_le_bytes());
    assert!(inspect_image(&bad_bits_type).is_err());
}

// ---------------------------------------------------------------------------
// General
// ---------------------------------------------------------------------------

#[test]
fn rejects_unrecognized_input() {
    assert!(inspect_image(&[]).is_err());
    assert!(inspect_image(b"not an image").is_err());
    assert!(inspect_image(b"RIFF\x04\x00\x00\x00WAVE").is_err());
    assert!(inspect_image(b"\x89PNG\r\n\x1b\nrest").is_err());
    assert!(inspect_image(b"GIF88a\x01\x00\x01\x00\x00\x00\x00").is_err());
    assert!(inspect_image(b"II+\0rest").is_err());
}

#[test]
fn metadata_is_deterministic() {
    let samples = [
        simple_png(3, 2, 8, 2),
        apng_bytes(100, 0),
        gif_bytes(&[5, 10], Some(0), false),
        animated_webp(&[10, 20], 0, false),
        jpeg_bytes(10, 10, 0xc0, true, false),
        bmp_file(4, 5, 24),
        tiff_le(7, 9, 8),
    ];
    for bytes in samples {
        let first = inspect_image(&bytes).unwrap();
        let second = inspect_image(&bytes).unwrap();
        assert_eq!(first, second);
        assert_eq!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&second).unwrap()
        );
    }
}

// ---------------------------------------------------------------------------
// AVIF / HEIC / HEIF (ISOBMFF metadata)
// ---------------------------------------------------------------------------

fn iso_box(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(payload);
    out
}

fn iso_fullbox(typ: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut data = vec![
        version,
        ((flags >> 16) & 0xff) as u8,
        ((flags >> 8) & 0xff) as u8,
        (flags & 0xff) as u8,
    ];
    data.extend_from_slice(payload);
    iso_box(typ, &data)
}

fn iso_ftyp(major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(major);
    payload.extend_from_slice(&0u32.to_be_bytes());
    for brand in compatible {
        payload.extend_from_slice(*brand);
    }
    iso_box(b"ftyp", &payload)
}

fn iso_infe(item_id: u16, item_type: &[u8; 4], name: &str) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&item_id.to_be_bytes());
    payload.extend_from_slice(&0u16.to_be_bytes());
    payload.extend_from_slice(item_type);
    payload.extend_from_slice(name.as_bytes());
    payload.push(0);
    iso_fullbox(b"infe", 2, 0, &payload)
}

fn iso_iinf(items: &[Vec<u8>]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&(items.len() as u16).to_be_bytes());
    for item in items {
        payload.extend_from_slice(item);
    }
    iso_fullbox(b"iinf", 0, 0, &payload)
}

fn iso_ispe(width: u32, height: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&width.to_be_bytes());
    payload.extend_from_slice(&height.to_be_bytes());
    iso_fullbox(b"ispe", 0, 0, &payload)
}

fn iso_pixi(bits: &[u8]) -> Vec<u8> {
    let mut payload = vec![bits.len() as u8];
    payload.extend_from_slice(bits);
    iso_fullbox(b"pixi", 0, 0, &payload)
}

fn iso_av1c(flags: u8) -> Vec<u8> {
    iso_box(b"av1C", &[0x81, 0x00, flags, 0x00])
}

fn iso_ipma(version: u8, entries: &[(u32, &[u8])]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for (item_id, indices) in entries {
        if version == 0 {
            payload.extend_from_slice(&(*item_id as u16).to_be_bytes());
        } else {
            payload.extend_from_slice(&item_id.to_be_bytes());
        }
        payload.push(indices.len() as u8);
        payload.extend_from_slice(indices);
    }
    iso_fullbox(b"ipma", version, 0, &payload)
}

fn iso_auxc(aux_type: &str) -> Vec<u8> {
    let mut payload = aux_type.as_bytes().to_vec();
    payload.push(0);
    iso_fullbox(b"auxC", 0, 0, &payload)
}

fn iso_colr_nclx() -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(b"nclx");
    payload.extend_from_slice(&1u16.to_be_bytes());
    payload.extend_from_slice(&13u16.to_be_bytes());
    payload.extend_from_slice(&6u16.to_be_bytes());
    payload.push(0x80);
    iso_box(b"colr", &payload)
}

fn avif_metadata_builder(mdat: &[u8]) -> Vec<u8> {
    let mut ipco_payload = Vec::new();
    // Property order matters: ipma uses 1-based indices.
    ipco_payload.extend_from_slice(&iso_ispe(100, 50));
    ipco_payload.extend_from_slice(&iso_pixi(&[8, 8, 8]));
    ipco_payload.extend_from_slice(&iso_av1c(0x0c));
    ipco_payload.extend_from_slice(&iso_box(b"irot", &[1]));
    ipco_payload.extend_from_slice(&iso_box(b"imir", &[0]));
    ipco_payload.extend_from_slice(&iso_colr_nclx());
    ipco_payload.extend_from_slice(&iso_auxc("urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"));
    let ipco = iso_box(b"ipco", &ipco_payload);
    let ipma = iso_ipma(0, &[(1, &[1, 2, 3, 4, 5, 6]), (2, &[7])]);
    let mut iref_payload = Vec::new();
    let mut auxl_payload = Vec::new();
    auxl_payload.extend_from_slice(&2u16.to_be_bytes());
    auxl_payload.extend_from_slice(&1u16.to_be_bytes());
    auxl_payload.extend_from_slice(&1u16.to_be_bytes());
    iref_payload.extend_from_slice(&iso_box(b"auxl", &auxl_payload));
    let iref = iso_fullbox(b"iref", 0, 0, &iref_payload);
    let iprp = iso_box(b"iprp", &[ipco, ipma].concat());

    let mut meta_payload = Vec::new();
    meta_payload.extend_from_slice(&iso_fullbox(b"pitm", 0, 0, &1u16.to_be_bytes()));
    meta_payload.extend_from_slice(&iso_iinf(&[
        iso_infe(1, b"av01", "Primary"),
        iso_infe(2, b"auxl", "Alpha"),
    ]));
    meta_payload.extend_from_slice(&iprp);
    meta_payload.extend_from_slice(&iref);
    let meta = iso_fullbox(b"meta", 0, 0, &meta_payload);

    let mut out = iso_ftyp(b"avif", &[b"mif1", b"avif"]);
    out.extend_from_slice(&meta);
    out.extend_from_slice(&iso_box(b"mdat", mdat));
    out
}

fn visual_sample_entry(codec: &[u8; 4], auxc: Option<&Vec<u8>>) -> Vec<u8> {
    let mut payload = vec![0u8; 78];
    if let Some(auxc) = auxc {
        payload.extend_from_slice(auxc);
    }
    iso_box(codec, &payload)
}

fn iso_stsd(entry: &[u8]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_be_bytes());
    payload.extend_from_slice(entry);
    iso_fullbox(b"stsd", 0, 0, &payload)
}

fn avif_sequence_builder() -> Vec<u8> {
    // Minimal meta without ispe: dimensions come from the video track tkhd.
    let mut meta_payload = Vec::new();
    meta_payload.extend_from_slice(&iso_fullbox(b"pitm", 0, 0, &1u16.to_be_bytes()));
    meta_payload.extend_from_slice(&iso_iinf(&[iso_infe(1, b"av01", "")]));
    let meta = iso_fullbox(b"meta", 0, 0, &meta_payload);

    let mut mvhd_payload = vec![0u8; 32];
    let timescale = 1000u32;
    let duration = 2000u32;
    mvhd_payload[8..12].copy_from_slice(&timescale.to_be_bytes());
    mvhd_payload[12..16].copy_from_slice(&duration.to_be_bytes());
    let mvhd = iso_fullbox(b"mvhd", 0, 0, &mvhd_payload);

    let make_tkhd = |width: u32, height: u32| -> Vec<u8> {
        let mut payload = vec![0u8; 84];
        let fixed = |value: u32| -> u32 { value.saturating_mul(65_536) };
        let len = payload.len();
        payload[len - 8..len - 4].copy_from_slice(&fixed(width).to_be_bytes());
        payload[len - 4..len].copy_from_slice(&fixed(height).to_be_bytes());
        iso_fullbox(b"tkhd", 0, 0, &payload)
    };
    let make_mdhd = || -> Vec<u8> {
        let mut payload = vec![0u8; 20];
        payload[8..12].copy_from_slice(&1000u32.to_be_bytes());
        payload[12..16].copy_from_slice(&2000u32.to_be_bytes());
        iso_fullbox(b"mdhd", 0, 0, &payload)
    };
    let make_hdlr = |handler: &[u8; 4]| -> Vec<u8> {
        let mut payload = vec![0u8; 12];
        payload[4..8].copy_from_slice(handler);
        iso_fullbox(b"hdlr", 0, 0, &payload)
    };
    let make_stsz = |count: u32| -> Vec<u8> {
        let mut payload = vec![0u8; 12];
        payload[4..8].copy_from_slice(&count.to_be_bytes());
        iso_fullbox(b"stsz", 0, 0, &payload)
    };

    let video_trak = iso_box(
        b"trak",
        &[
            make_tkhd(64, 48),
            iso_box(
                b"mdia",
                &[
                    make_mdhd(),
                    make_hdlr(b"vide"),
                    iso_box(b"minf", &iso_box(b"stbl", &make_stsz(3))),
                ]
                .concat(),
            ),
        ]
        .concat(),
    );
    let auxc = iso_auxc("urn:mpeg:mpegB:cicp:systems:auxiliary:alpha");
    let aux_trak = iso_box(
        b"trak",
        &[
            make_tkhd(64, 48),
            iso_box(
                b"mdia",
                &[
                    make_mdhd(),
                    make_hdlr(b"auxv"),
                    iso_box(
                        b"minf",
                        &iso_box(
                            b"stbl",
                            &[
                                make_stsz(1),
                                iso_stsd(&visual_sample_entry(b"hvc1", Some(&auxc))),
                            ]
                            .concat(),
                        ),
                    ),
                ]
                .concat(),
            ),
        ]
        .concat(),
    );
    let moov = iso_box(b"moov", &[mvhd, video_trak, aux_trak].concat());

    let mut out = iso_ftyp(b"avis", &[b"avif", b"msf1"]);
    out.extend_from_slice(&meta);
    out.extend_from_slice(&moov);
    out.extend_from_slice(&iso_box(b"mdat", b"animation-payload"));
    out
}

#[test]
fn inspects_avif_isobmff_metadata() {
    let mdat = b"pixeldata-xyz";
    let bytes = avif_metadata_builder(mdat);
    let value = inspect_image(&bytes).unwrap();
    assert_eq!(value["format"], "avif");
    assert_eq!(value["width"], 100);
    assert_eq!(value["height"], 50);
    assert_eq!(value["frames"], 1);
    assert_eq!(value["animated"], false);
    assert_eq!(value["brand"], "avif");
    assert_eq!(value["compatible_brands"][0], "mif1");
    assert_eq!(value["has_alpha"], true);
    assert_eq!(value["bit_depth"], 8);
    assert_eq!(value["bits_per_channel"][0], 8);
    assert_eq!(value["chroma_format"], "4:2:0");
    assert_eq!(value["pixel_format"], "av1");
    assert_eq!(value["primary_item_type"], "av01");
    assert_eq!(value["item_count"], 2);
    assert_eq!(value["items"][0]["id"], 1);
    assert_eq!(value["items"][0]["type"], "av01");
    assert_eq!(value["items"][0]["name"], "Primary");
    assert_eq!(value["property_count"], 7);
    assert_eq!(value["ipma_association_count"], 7);
    assert_eq!(value["auxiliary_items"], 1);
    assert_eq!(value["auxiliary_tracks"], 0);
    assert_eq!(value["track_count"], 0);
    assert_eq!(value["sequence"], false);
    assert_eq!(value["transforms"]["irot_degrees"], 90);
    assert_eq!(value["transforms"]["imir_axis"], 0);
    assert_eq!(value["color"]["primaries"], 1);
    assert_eq!(value["color"]["full_range"], true);
    assert_eq!(
        value["aux_types"][0],
        "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"
    );
    let mut hasher = Sha256::new();
    hasher.update(mdat);
    assert_eq!(value["payload_sha256"], sha256_hex(&hasher));
    assert_eq!(inspect_image(&bytes).unwrap(), value);
}

#[test]
fn inspects_avif_sequence_tracks_alpha_and_duration() {
    let bytes = avif_sequence_builder();
    let value = inspect_image(&bytes).unwrap();
    assert_eq!(value["format"], "avif");
    assert_eq!(value["width"], 64);
    assert_eq!(value["height"], 48);
    assert_eq!(value["frames"], 3);
    assert_eq!(value["animated"], true);
    assert_eq!(value["sequence"], true);
    assert_eq!(value["track_count"], 2);
    assert_eq!(value["frame_count_hint"], 3);
    assert_eq!(value["duration_ms"], 2000);
    assert_eq!(value["has_alpha"], true);
    assert_eq!(value["auxiliary_tracks"], 1);
    assert_eq!(value["pixel_format"], "av1");
    let tracks = value["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0]["handler"], "vide");
    assert_eq!(tracks[0]["width"], 64);
    assert_eq!(tracks[0]["height"], 48);
    assert_eq!(tracks[0]["duration_ms"], 2000);
    assert_eq!(tracks[0]["sample_count"], 3);
    assert_eq!(tracks[1]["handler"], "auxv");
    assert_eq!(tracks[1]["auxiliary"], true);
    assert_eq!(tracks[1]["alpha"], true);
    assert_eq!(tracks[1]["codec"], "hvc1");
    assert!(tracks[1]["aux_type"].as_str().unwrap().contains("alpha"));
}

#[test]
fn isobmff_image_rejects_non_image_and_malformed_boxes() {
    let audio = iso_ftyp(b"M4A ", &[b"isom"]);
    assert!(inspect_image(&audio).is_err());

    let valid = avif_metadata_builder(b"payload");
    assert!(inspect_image(&valid[..12]).is_err());
    let mut bad_signature = valid.clone();
    bad_signature[0..4].copy_from_slice(b"notf");
    assert!(inspect_image(&bad_signature).is_err());

    let mut box_too_small = iso_ftyp(b"avif", &[]);
    box_too_small[0..4].copy_from_slice(&4u32.to_be_bytes());
    assert!(inspect_image(&box_too_small).is_err());

    let mut box_exceeds_parent = iso_ftyp(b"avif", &[]);
    box_exceeds_parent[0..4].copy_from_slice(&1000u32.to_be_bytes());
    assert!(inspect_image(&box_exceeds_parent).is_err());

    // AVIF ftyp with no meta/data: dimensions are missing.
    assert!(inspect_image(&iso_ftyp(b"avif", &[b"mif1"])).is_err());

    // Truncated meta fullbox header.
    let mut truncated_meta = iso_ftyp(b"avif", &[b"mif1"]);
    truncated_meta.extend_from_slice(&iso_box(b"meta", &[0, 0]));
    assert!(inspect_image(&truncated_meta).is_err());
}

// ---------------------------------------------------------------------------
// Animation frame metadata scanner
// ---------------------------------------------------------------------------

#[test]
fn scans_animation_frame_metadata_for_gif_apng_and_webp() {
    let gif = gif_bytes(&[10, 20], Some(3), true);
    let info = inspect_animation(&gif).unwrap();
    assert_eq!(info.format, "gif");
    assert_eq!((info.width, info.height), (5, 4));
    assert_eq!(info.frame_count, 2);
    assert!(info.animated);
    assert_eq!(info.frames.len(), 2);
    assert_eq!(info.frames[0].width, 2);
    assert_eq!(info.frames[0].height, 2);
    assert_eq!(info.frames[0].offset_x, 0);
    assert_eq!(info.frames[0].duration_ms, 100);
    assert_eq!(info.frames[0].disposal, Some(0));
    assert_eq!(info.frames[0].transparent, Some(true));
    assert_eq!(info.frames[1].duration_ms, 200);
    assert_eq!(info.frames[0].digest.len(), 64);
    assert_ne!(info.frames[0].digest, info.frames[1].digest);
    assert!(!info.frames_truncated);

    let apng = apng_bytes(200, 0);
    let info = inspect_animation(&apng).unwrap();
    assert_eq!(info.format, "apng");
    assert_eq!((info.width, info.height), (4, 3));
    assert_eq!(info.frame_count, 2);
    assert!(info.animated);
    assert_eq!(info.frames.len(), 2);
    assert_eq!(info.frames[0].duration_ms, 100);
    assert_eq!(info.frames[1].duration_ms, 200);
    assert_eq!(info.frames[0].disposal, Some(0));
    assert_eq!(info.frames[0].blend, Some(0));
    assert_eq!(info.frames[0].width, 4);
    assert_eq!(info.frames[0].height, 3);
    assert_eq!(info.frames[0].digest.len(), 64);

    let webp = animated_webp(&[100, 250], 7, true);
    let info = inspect_animation(&webp).unwrap();
    assert_eq!(info.format, "webp");
    assert_eq!((info.width, info.height), (10, 20));
    assert_eq!(info.frame_count, 2);
    assert!(info.animated);
    assert_eq!(info.frames[0].duration_ms, 100);
    assert_eq!(info.frames[1].duration_ms, 250);
    assert_eq!(info.frames[0].disposal, Some(0));
    assert_eq!(info.frames[0].blend, Some(0));
    assert_eq!(info.frames[0].width, 1);
    assert_eq!(info.frames[0].height, 1);
    assert_eq!(info.frames[0].digest.len(), 64);
}

#[test]
fn scans_static_animation_info_and_rejects_malformed() {
    let png = simple_png(4, 3, 8, 6);
    let info = inspect_animation(&png).unwrap();
    assert_eq!(info.format, "png");
    assert!(!info.animated);
    assert_eq!(info.frame_count, 1);
    assert_eq!(info.frames.len(), 1);
    assert_eq!(info.frames[0].digest.len(), 64);

    let webp = webp_bytes(&[webp_chunk(b"VP8L", &vp8l_data(5, 7, true))]);
    let info = inspect_animation(&webp).unwrap();
    assert_eq!(info.format, "webp");
    assert!(!info.animated);
    assert_eq!(info.frame_count, 1);
    assert_eq!(info.frames.len(), 1);

    assert!(inspect_animation(b"not an animation").is_err());
    let mut truncated_gif = gif_bytes(&[10], None, false);
    truncated_gif.pop();
    assert!(inspect_animation(&truncated_gif).is_err());
    let mut truncated_webp = animated_webp(&[100], 0, false);
    truncated_webp.pop();
    assert!(inspect_animation(&truncated_webp).is_err());
    let mismatched_apng = png_bytes(&[
        png_chunk(b"IHDR", &ihdr_data(2, 2, 8, 6)),
        png_chunk(b"acTL", &{
            let mut data = Vec::new();
            data.extend_from_slice(&2u32.to_be_bytes());
            data.extend_from_slice(&0u32.to_be_bytes());
            data
        }),
        png_chunk(b"fcTL", &fctl_data(0, 2, 2, 10, 100, 0, 0)),
        png_chunk(b"IDAT", &[0x00]),
        png_chunk(b"IEND", &[]),
    ]);
    assert!(inspect_animation(&mismatched_apng).is_err());
}
