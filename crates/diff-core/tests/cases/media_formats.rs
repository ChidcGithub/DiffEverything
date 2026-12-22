use diff_core::model::{DiffBody, DiffStatus};
use diff_core::{DiffEngine, DiffOptions};
use image::{Delay, Rgba, RgbaImage};
use std::io::Write as _;
use std::path::{Path, PathBuf};

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn lazy_engine() -> DiffEngine {
    let mut options = DiffOptions::default();
    options.lazy = true;
    options.jobs = 1;
    DiffEngine::new(options)
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_i16(out: &mut Vec<u8>, value: i16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_pascal(out: &mut Vec<u8>, name: &str, padding: usize) {
    out.push(name.len() as u8);
    out.extend_from_slice(name.as_bytes());
    let consumed = 1 + name.len();
    let remainder = consumed % padding;
    if remainder != 0 {
        out.extend(std::iter::repeat_n(0u8, padding - remainder));
    }
}

fn psd_resource(id: u16, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"8BIM");
    put_u16(&mut out, id);
    put_pascal(&mut out, "", 2);
    put_u32(&mut out, data.len() as u32);
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

fn build_psd(
    width: u32,
    height: u32,
    name: &str,
    opacity: u8,
    pixel: &[u8],
    reverse_resources: bool,
) -> Vec<u8> {
    let mut resources = [
        psd_resource(1039, b"icc-profile-bytes"),
        psd_resource(1060, b"<xmp>old</xmp>"),
    ];
    if reverse_resources {
        resources.reverse();
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"8BPS");
    put_u16(&mut out, 1);
    out.extend_from_slice(&[0u8; 6]);
    put_u16(&mut out, 4);
    put_u32(&mut out, height);
    put_u32(&mut out, width);
    put_u16(&mut out, 8);
    put_u16(&mut out, 3);
    put_u32(&mut out, 0);
    let resource_section: Vec<u8> = resources.concat();
    put_u32(&mut out, resource_section.len() as u32);
    out.extend_from_slice(&resource_section);

    let mut record = Vec::new();
    put_i32(&mut record, 0);
    put_i32(&mut record, 0);
    put_i32(&mut record, 3);
    put_i32(&mut record, 2);
    put_u16(&mut record, 1);
    put_i16(&mut record, 0);
    put_u32(&mut record, (2 + pixel.len()) as u32);
    record.extend_from_slice(b"8BIM");
    record.extend_from_slice(b"norm");
    record.push(opacity);
    record.push(0);
    record.push(0);
    record.push(0);
    let mut extra = Vec::new();
    put_u32(&mut extra, 0);
    put_u32(&mut extra, 0);
    put_pascal(&mut extra, name, 4);
    if extra.len() % 2 == 1 {
        extra.push(0);
    }
    put_u32(&mut record, extra.len() as u32);
    record.extend_from_slice(&extra);

    let mut layer_info = Vec::new();
    put_i16(&mut layer_info, 1);
    layer_info.extend_from_slice(&record);
    put_u16(&mut layer_info, 0);
    layer_info.extend_from_slice(pixel);
    while layer_info.len() % 4 != 0 {
        layer_info.push(0);
    }
    let mut layer_mask = Vec::new();
    put_u32(&mut layer_mask, layer_info.len() as u32);
    layer_mask.extend_from_slice(&layer_info);
    put_u32(&mut out, layer_mask.len() as u32);
    out.extend_from_slice(&layer_mask);
    put_u16(&mut out, 0);
    out.extend_from_slice(&[1, 2, 3, 4]);
    out
}

fn build_ora(opacity: &str, image_data: &[u8], reverse_entries: bool) -> Vec<u8> {
    let stack = format!(
        r#"<image w="16" h="12" name="Doc"><stack><layer name="Layer" src="data/layer0.png" x="1" y="2" opacity="{opacity}" visibility="visible" composite-op="svg:src-over"/></stack></image>"#
    );
    let mut files: Vec<(&str, &[u8])> = vec![
        ("mimetype", b"image/openraster"),
        ("stack.xml", stack.as_bytes()),
        ("data/layer0.png", image_data),
    ];
    if reverse_entries {
        files.reverse();
    }
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in files {
            writer.start_file(name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer
}

fn exr_attribute(out: &mut Vec<u8>, name: &str, typ: &str, data: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.extend_from_slice(typ.as_bytes());
    out.push(0);
    out.extend_from_slice(&(data.len() as i32).to_le_bytes());
    out.extend_from_slice(data);
}

fn build_exr(
    width: u32,
    height: u32,
    comment: &str,
    frame: i32,
    custom: &str,
    reverse_attributes: bool,
) -> Vec<u8> {
    let mut channels = Vec::new();
    channels.extend_from_slice(b"R\0");
    channels.extend_from_slice(&1i32.to_le_bytes());
    channels.push(0);
    channels.extend_from_slice(&[0, 0, 0]);
    channels.extend_from_slice(&1i32.to_le_bytes());
    channels.extend_from_slice(&1i32.to_le_bytes());
    channels.push(0);
    let box2i = |x_max: i32, y_max: i32| -> Vec<u8> {
        let mut data = Vec::new();
        for value in [0i32, 0, x_max, y_max] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        data
    };
    let mut center = Vec::new();
    center.extend_from_slice(&0.0f32.to_le_bytes());
    center.extend_from_slice(&0.0f32.to_le_bytes());
    let mut attrs: Vec<(&str, &str, Vec<u8>)> = vec![
        ("channels", "chlist", channels),
        ("compression", "compression", vec![0]),
        (
            "dataWindow",
            "box2i",
            box2i(width as i32 - 1, height as i32 - 1),
        ),
        (
            "displayWindow",
            "box2i",
            box2i(width as i32 - 1, height as i32 - 1),
        ),
        ("lineOrder", "lineOrder", vec![0]),
        ("pixelAspectRatio", "float", (1.0f32).to_le_bytes().to_vec()),
        ("screenWindowCenter", "v2f", center),
        (
            "screenWindowWidth",
            "float",
            (1.0f32).to_le_bytes().to_vec(),
        ),
        ("frame", "int", frame.to_le_bytes().to_vec()),
        ("comments", "string", comment.as_bytes().to_vec()),
        ("custom", "string", custom.as_bytes().to_vec()),
    ];
    if reverse_attributes {
        attrs.reverse();
    }
    let mut header = Vec::new();
    for (name, typ, data) in &attrs {
        exr_attribute(&mut header, name, typ, data);
    }
    header.push(0);
    let mut out = Vec::new();
    out.extend_from_slice(&20_000_630u32.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&header);
    let table_start = out.len();
    let table_len = height as usize * 8;
    let chunk_start = table_start + table_len;
    for index in 0..height as usize {
        out.extend_from_slice(&((chunk_start + index) as u64).to_le_bytes());
    }
    out.extend_from_slice(b"exr-chunk-data");
    out
}

fn iso_box(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(payload);
    out
}

fn iso_fullbox(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut data = vec![0u8; 4];
    data.extend_from_slice(payload);
    iso_box(typ, &data)
}

fn build_avif(width: u32, height: u32, payload: &[u8]) -> Vec<u8> {
    let mut ftyp_payload = Vec::new();
    ftyp_payload.extend_from_slice(b"avif");
    ftyp_payload.extend_from_slice(&0u32.to_be_bytes());
    ftyp_payload.extend_from_slice(b"mif1");
    let ftyp = iso_box(b"ftyp", &ftyp_payload);

    let mut ispe_payload = Vec::new();
    ispe_payload.extend_from_slice(&width.to_be_bytes());
    ispe_payload.extend_from_slice(&height.to_be_bytes());
    let ispe = iso_fullbox(b"ispe", &ispe_payload);
    let pixi = iso_fullbox(b"pixi", &[3, 8, 8, 8]);
    let av1c = iso_box(b"av1C", &[0x81, 0x00, 0x0c, 0x00]);
    let ipco = iso_box(b"ipco", &[ispe, pixi, av1c].concat());
    let mut ipma_payload = Vec::new();
    ipma_payload.extend_from_slice(&1u32.to_be_bytes());
    ipma_payload.extend_from_slice(&1u16.to_be_bytes());
    ipma_payload.push(3);
    ipma_payload.extend_from_slice(&[1, 2, 3]);
    let ipma = iso_fullbox(b"ipma", &ipma_payload);
    let iprp = iso_box(b"iprp", &[ipco, ipma].concat());

    let mut infe_payload = Vec::new();
    infe_payload.extend_from_slice(&1u16.to_be_bytes());
    infe_payload.extend_from_slice(&0u16.to_be_bytes());
    infe_payload.extend_from_slice(b"av01");
    infe_payload.push(0);
    let infe = iso_fullbox(b"infe", &infe_payload);
    let mut iinf_payload = Vec::new();
    iinf_payload.extend_from_slice(&1u16.to_be_bytes());
    iinf_payload.extend_from_slice(&infe);
    let iinf = iso_fullbox(b"iinf", &iinf_payload);
    let pitm = iso_fullbox(b"pitm", &1u16.to_be_bytes());
    let meta = iso_fullbox(b"meta", &[pitm, iinf, iprp].concat());

    let mut out = ftyp;
    out.extend_from_slice(&meta);
    out.extend_from_slice(&iso_box(b"mdat", payload));
    out
}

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
            encoder
                .encode_frame(image::Frame::from_parts(
                    image.clone(),
                    0,
                    0,
                    Delay::from_numer_denom_ms(*delay_ms as u32, 1),
                ))
                .unwrap();
        }
    }
    bytes
}

#[test]
fn compares_psd_ora_and_exr_semantically_including_lazy_mode() {
    let dir = tempfile::tempdir().unwrap();
    let psd_old = write_file(
        dir.path(),
        "old.psd",
        &build_psd(16, 12, "Layer", 255, &[1, 2, 3, 4], false),
    );
    let psd_new = write_file(
        dir.path(),
        "new.psd",
        &build_psd(16, 12, "Layer", 128, &[1, 2, 3, 4], false),
    );
    let psd_equiv = write_file(
        dir.path(),
        "equiv.psd",
        &build_psd(16, 12, "Layer", 255, &[1, 2, 3, 4], true),
    );
    for engine in [engine(), lazy_engine()] {
        let report = engine.compare(&psd_old, &psd_new).unwrap();
        assert_eq!(report.status, DiffStatus::Different);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, "psd");
                assert!(diff.changes.iter().any(|change| {
                    change.path.contains("opacity") || change.path.contains("sha256")
                }));
            }
            other => panic!("expected PSD structured diff, got {other:?}"),
        }
        let equal = engine.compare(&psd_old, &psd_old).unwrap();
        assert_eq!(equal.status, DiffStatus::Equal);
        let semantic_equal = engine.compare(&psd_old, &psd_equiv).unwrap();
        assert_eq!(
            semantic_equal.status,
            DiffStatus::Equal,
            "{:?}",
            semantic_equal.warnings
        );
        assert!(matches!(semantic_equal.root.body, DiffBody::Structured(_)));
    }

    let ora_old = write_file(
        dir.path(),
        "old.ora",
        &build_ora("1.0", b"layer-pixels-old", false),
    );
    let ora_new = write_file(
        dir.path(),
        "new.ora",
        &build_ora("0.5", b"layer-pixels-old", false),
    );
    let ora_equiv = write_file(
        dir.path(),
        "equiv.ora",
        &build_ora("1.0", b"layer-pixels-old", true),
    );
    for engine in [engine(), lazy_engine()] {
        let report = engine.compare(&ora_old, &ora_new).unwrap();
        assert_eq!(report.status, DiffStatus::Different);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, "ora");
                assert!(diff.changes.iter().any(|change| {
                    change.path.contains("opacity") || change.path.contains("stack.children")
                }));
            }
            other => panic!("expected ORA structured diff, got {other:?}"),
        }
        assert_eq!(
            engine.compare(&ora_old, &ora_old).unwrap().status,
            DiffStatus::Equal
        );
        let semantic_equal = engine.compare(&ora_old, &ora_equiv).unwrap();
        assert_eq!(
            semantic_equal.status,
            DiffStatus::Equal,
            "{:?}",
            semantic_equal.warnings
        );
        assert!(matches!(semantic_equal.root.body, DiffBody::Structured(_)));
    }

    let exr_old = write_file(
        dir.path(),
        "old.exr",
        &build_exr(8, 3, "old comment", 10, "custom-old", false),
    );
    let exr_new = write_file(
        dir.path(),
        "new.exr",
        &build_exr(8, 3, "new comment", 11, "custom-new", false),
    );
    let exr_equiv = write_file(
        dir.path(),
        "equiv.exr",
        &build_exr(8, 3, "old comment", 10, "custom-old", true),
    );
    for engine in [engine(), lazy_engine()] {
        let report = engine.compare(&exr_old, &exr_new).unwrap();
        assert_eq!(report.status, DiffStatus::Different);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, "exr");
                assert!(
                    diff.changes
                        .iter()
                        .any(|change| change.path.contains("comments"))
                );
                assert!(
                    diff.changes
                        .iter()
                        .any(|change| change.path.contains("frame"))
                );
                assert!(
                    diff.changes
                        .iter()
                        .any(|change| change.path.contains("custom"))
                );
            }
            other => panic!("expected EXR structured diff, got {other:?}"),
        }
        assert_eq!(
            engine.compare(&exr_old, &exr_old).unwrap().status,
            DiffStatus::Equal
        );
        let semantic_equal = engine.compare(&exr_old, &exr_equiv).unwrap();
        assert_eq!(
            semantic_equal.status,
            DiffStatus::Equal,
            "{:?}",
            semantic_equal.warnings
        );
        assert!(matches!(semantic_equal.root.body, DiffBody::Structured(_)));
    }
}

#[test]
fn malformed_psd_ora_exr_fall_back_to_binary() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("bad.psd", b"8BPS-not-really".as_slice()),
        ("bad.ora", b"PK\x03\x04not-an-openraster".as_slice()),
        ("bad.exr", &[0x76, 0x2f, 0x31, 0x01, 0, 0, 0, 0, 0, 0][..]),
    ];
    for (name, bytes) in cases {
        let left = write_file(dir.path(), &format!("left-{name}"), bytes);
        let mut mutated = bytes.to_vec();
        mutated.push(42);
        let right = write_file(dir.path(), &format!("right-{name}"), &mutated);
        for engine in [engine(), lazy_engine()] {
            let report = engine.compare(&left, &right).unwrap();
            assert_eq!(report.status, DiffStatus::Different, "{name}");
            assert!(
                matches!(report.root.body, DiffBody::Binary(_)),
                "{name}: expected binary fallback, got {:?}",
                report.root.body
            );
            assert!(
                report
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("falling back to binary")),
                "{name}: {:?}",
                report.warnings
            );
        }
    }
}

#[test]
fn avif_compares_container_metadata_without_pixel_decoder() {
    let dir = tempfile::tempdir().unwrap();
    let left = write_file(
        dir.path(),
        "old.avif",
        &build_avif(32, 24, b"avif-payload-old"),
    );
    let right = write_file(
        dir.path(),
        "new.avif",
        &build_avif(32, 24, b"avif-payload-new"),
    );
    let resized = write_file(
        dir.path(),
        "resized.avif",
        &build_avif(64, 48, b"avif-payload-old"),
    );
    for engine in [engine(), lazy_engine()] {
        let report = engine.compare(&left, &right).unwrap();
        assert_eq!(report.status, DiffStatus::Different);
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("metadata only")),
            "{:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Image(diff) => {
                assert!(diff.metadata_only);
                assert_eq!(diff.left_width, 32);
                assert_eq!(diff.right_width, 32);
                assert!(
                    diff.metadata
                        .iter()
                        .any(|field| field.path == "metadata/payload_sha256")
                );
                assert!(diff.animation.is_none());
            }
            other => panic!("expected metadata-only image diff, got {other:?}"),
        }
        let resized_report = engine.compare(&left, &resized).unwrap();
        match &resized_report.root.body {
            DiffBody::Image(diff) => {
                assert_eq!(diff.left_width, 32);
                assert_eq!(diff.right_width, 64);
            }
            other => panic!("expected metadata-only image diff, got {other:?}"),
        }
        assert_eq!(
            engine.compare(&left, &left).unwrap().status,
            DiffStatus::Equal
        );
    }

    let markdown = diff_core::render::markdown::render(&engine().compare(&left, &right).unwrap());
    assert!(markdown.contains("metadata only"), "{markdown}");
    let html = diff_core::render::html::render(&engine().compare(&left, &right).unwrap());
    assert!(html.contains("metadata only"), "{html}");

    // A file that claims AVIF via extension but has neither a decoder nor
    // parseable ISOBMFF metadata still falls back to binary.
    let broken_left = write_file(dir.path(), "broken-left.avif", b"not-avif-left");
    let broken_right = write_file(dir.path(), "broken-right.avif", b"not-avif-right");
    let fallback = engine().compare(&broken_left, &broken_right).unwrap();
    assert!(matches!(fallback.root.body, DiffBody::Binary(_)));
}

#[test]
fn animated_gif_frame_diff_is_reported_and_rendered() {
    let dir = tempfile::tempdir().unwrap();
    let first = solid(2, 2, [255, 0, 0, 255]);
    let green = solid(2, 2, [0, 255, 0, 255]);
    let blue = solid(2, 2, [0, 0, 255, 255]);
    let old = write_file(
        dir.path(),
        "old.gif",
        &encode_gif(&[(first.clone(), 100), (green, 100)]),
    );
    let new = write_file(
        dir.path(),
        "new.gif",
        &encode_gif(&[(first.clone(), 100), (blue, 200)]),
    );
    let single = write_file(dir.path(), "single.gif", &encode_gif(&[(first, 100)]));

    for engine in [engine(), lazy_engine()] {
        let report = engine.compare(&old, &new).unwrap();
        assert_eq!(report.status, DiffStatus::Different);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        match &report.root.body {
            DiffBody::Image(diff) => {
                let animation = diff.animation.as_ref().expect("animation diff");
                assert_eq!(animation.frames_compared, 2);
                assert_eq!(animation.decode_mode, "decoded");
                assert!(!animation.truncated);
                assert!(animation.frames[1].differing_pixels.unwrap_or(0) > 0);
                assert!(animation.frames_changed >= 1);
            }
            other => panic!("expected image diff, got {other:?}"),
        }
        let count_report = engine.compare(&old, &single).unwrap();
        assert_eq!(count_report.status, DiffStatus::Different);
        match &count_report.root.body {
            DiffBody::Image(diff) => {
                let animation = diff.animation.as_ref().expect("animation diff");
                assert_eq!(animation.left_frame_count, 2);
                assert_eq!(animation.right_frame_count, 1);
                assert_eq!(animation.frames_changed, 1);
                // First frame matches; only the animation comparison differs.
                assert_eq!(diff.differing_pixels, 0);
            }
            other => panic!("expected image diff, got {other:?}"),
        }
        assert_eq!(
            engine.compare(&old, &old).unwrap().status,
            DiffStatus::Equal
        );
    }

    let report = engine().compare(&old, &new).unwrap();
    let markdown = diff_core::render::markdown::render(&report);
    assert!(markdown.contains("Animation:"), "{markdown}");
    assert!(markdown.contains("frame 2"), "{markdown}");
    let ansi = diff_core::render::ansi::render(&report, &Default::default());
    assert!(ansi.contains("animation:"), "{ansi}");
    let html = diff_core::render::html::render(&report);
    assert!(html.contains("Animation"), "{html}");
}
