//! Unit tests for the comparison engine's private readers.
//!
//! Compiled as a child module of `src/engine.rs` through `#[path]`, so the
//! tests can call private archive readers directly. These paths sit behind the
//! whole-file size check in `compare_files`, so they cannot be reached through
//! the public API with the bundled fixtures.

use super::*;

fn fixture(relative: &str) -> std::path::PathBuf {
    let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

#[test]
fn cab_entries_respect_the_file_size_limit() {
    let bytes = fs::read(fixture("cab/old.cab")).unwrap();

    let mut ctx = Ctx::default();
    let entries = DiffEngine::new(DiffOptions::default())
        .read_cab_entries(&bytes, "old.cab", &mut ctx)
        .unwrap();
    assert!(!entries.is_empty(), "fixture must contain readable entries");
    assert!(
        ctx.warnings.is_empty(),
        "default limit must not warn: {:?}",
        ctx.warnings
    );

    // One byte per entry is below every fixture entry, so all of them are
    // skipped with a warning instead of being buffered without bound.
    let mut ctx = Ctx::default();
    let options = DiffOptions {
        max_file_bytes: 1,
        ..DiffOptions::default()
    };
    let entries = DiffEngine::new(options)
        .read_cab_entries(&bytes, "old.cab", &mut ctx)
        .unwrap();
    assert!(entries.is_empty(), "{:?}", entries.keys());
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("exceeds the detailed-diff limit")),
        "{:?}",
        ctx.warnings
    );
}

#[test]
fn cab_entry_limit_is_enforced_while_collecting_names() {
    let bytes = fs::read(fixture("cab/old.cab")).unwrap();
    let mut ctx = Ctx::default();
    let options = DiffOptions {
        max_zip_entries: 1,
        ..DiffOptions::default()
    };
    let entries = DiffEngine::new(options)
        .read_cab_entries(&bytes, "old.cab", &mut ctx)
        .unwrap();
    assert!(entries.len() <= 1);
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("cab entry limit")),
        "{:?}",
        ctx.warnings
    );
}

fn png_header(width: u32, height: u32) -> Vec<u8> {
    use image::ImageEncoder as _;
    let image = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 255]));
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(image.as_raw(), 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    bytes[16..20].copy_from_slice(&width.to_be_bytes());
    bytes[20..24].copy_from_slice(&height.to_be_bytes());
    let mut crc = flate2::Crc::new();
    crc.update(&bytes[12..29]);
    bytes[29..33].copy_from_slice(&crc.sum().to_be_bytes());
    bytes
}

#[test]
fn image_dimension_guard_rejects_oversized_headers() {
    let error = decode_image_bounded(&png_header(70_000, 100)).unwrap_err();
    assert!(error.contains("pixel safety limit"), "{error}");

    let error = decode_image_bounded(&png_header(20_000, 20_000)).unwrap_err();
    assert!(error.contains("pixel safety limit"), "{error}");
}

fn stored_ofd_with_pages(pages: &[(&str, &str)]) -> Vec<u8> {
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let manifest = r#"<ofd:OFD xmlns:ofd="http://www.ofdspec.org/2016"><ofd:DocBody><ofd:DocRoot>Doc_0/Document.xml</ofd:DocRoot></ofd:DocBody></ofd:OFD>"#;
        let mut document =
            String::from(r#"<ofd:Document xmlns:ofd="http://www.ofdspec.org/2016"><ofd:Pages>"#);
        for (index, _) in pages.iter().enumerate() {
            document.push_str(&format!(
                r#"<ofd:Page ID="{}" BaseLoc="Pages/Page_{}/Content.xml"/>"#,
                index + 1,
                index
            ));
        }
        document.push_str("</ofd:Pages></ofd:Document>");
        writer.start_file("OFD.xml", options).unwrap();
        writer.write_all(manifest.as_bytes()).unwrap();
        writer.start_file("Doc_0/Document.xml", options).unwrap();
        writer.write_all(document.as_bytes()).unwrap();
        for (part, text) in pages {
            let page = format!(
                r#"<ofd:Page xmlns:ofd="http://www.ofdspec.org/2016"><ofd:Content><ofd:TextObject ID="1"><ofd:TextCode X="0" Y="0">{text}</ofd:TextCode></ofd:TextObject></ofd:Content></ofd:Page>"#
            );
            writer
                .start_file(format!("Doc_0/Pages/{part}/Content.xml"), options)
                .unwrap();
            writer.write_all(page.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer
}

#[test]
fn ofd_budget_and_block_limits_propagate_from_engine() {
    let left = stored_ofd_with_pages(&[("Page_0", "Alpha"), ("Page_1", "Beta")]);
    let right = stored_ofd_with_pages(&[("Page_0", "Alpha"), ("Page_1", "Gamma")]);
    let engine = DiffEngine::new(DiffOptions {
        jobs: 1,
        max_doc_blocks: 1,
        ..DiffOptions::default()
    });
    let mut ctx = Ctx::default();
    let node = engine
        .compare_bytes_internal(
            "doc.ofd",
            "doc.ofd",
            &left,
            &right,
            FileKind::Ofd,
            FileKind::Ofd,
            0,
            &mut ctx,
        )
        .unwrap();
    assert_eq!(node.completeness, ComparisonCompleteness::Truncated);
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("document block limit (1) reached")),
        "{:?}",
        ctx.warnings
    );

    let engine = DiffEngine::new(DiffOptions {
        jobs: 1,
        ..DiffOptions::default()
    });
    let mut ctx = Ctx {
        budget: Arc::new(ResourceBudget::new(16)),
        ..Ctx::default()
    };
    let node = engine
        .compare_bytes_internal(
            "doc.ofd",
            "doc.ofd",
            &left,
            &right,
            FileKind::Ofd,
            FileKind::Ofd,
            0,
            &mut ctx,
        )
        .unwrap();
    assert_eq!(node.completeness, ComparisonCompleteness::Truncated);
    assert!(
        matches!(node.body, DiffBody::Unsupported(_)),
        "{:?}",
        node.body
    );
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("expanded-bytes budget exhausted")),
        "{:?}",
        ctx.warnings
    );
}

#[test]
fn zip_lzma_validates_crc32_and_accepts_valid_entries() {
    let mut bytes = fs::read(fixture("zip-methods/old-lzma.zip")).unwrap();
    let valid = bytes.clone();
    let engine = DiffEngine::new(DiffOptions::default());
    let mut ctx = Ctx::default();
    let stream = engine
        .open_zip_stream(&bytes, "old-lzma.zip", &mut ctx)
        .unwrap();
    let expected = stream
        .read("a.txt", &mut ctx)
        .unwrap()
        .expect("valid LZMA entry");
    assert!(!expected.is_empty());

    // Corrupt the CRC field in both local file headers and central directory
    // headers while leaving the compressed LZMA data valid.
    let mut offset = 0usize;
    while let Some(position) = bytes[offset..]
        .windows(4)
        .position(|window| window == b"PK\x03\x04")
    {
        let start = offset + position;
        if start + 18 <= bytes.len() {
            bytes[start + 14] ^= 0xff;
        }
        offset = start + 4;
    }
    offset = 0usize;
    while let Some(position) = bytes[offset..]
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
    {
        let start = offset + position;
        if start + 20 <= bytes.len() {
            bytes[start + 16] ^= 0xff;
        }
        offset = start + 4;
    }
    let mut ctx = Ctx::default();
    let stream = engine
        .open_zip_stream(&bytes, "bad-lzma.zip", &mut ctx)
        .unwrap();
    let error = stream.read("a.txt", &mut ctx).unwrap_err();
    assert!(error.to_string().contains("CRC-32 mismatch"), "{error}");

    // Comparing the corrupted archive against the original must not take the
    // raw compressed-range shortcut: it must attempt decoding and surface the
    // CRC mismatch instead of reporting equal entries.
    let mut ctx = Ctx::default();
    let error = engine
        .compare_zip_bytes("bad-lzma.zip", &bytes, &valid, 0, &mut ctx)
        .unwrap_err();
    assert!(error.to_string().contains("CRC-32 mismatch"), "{error}");
}

#[test]
fn zip_lzma_compressed_payload_respects_the_limit() {
    // The `zip` writer cannot produce LZMA entries, so the archive is laid
    // out by hand: a method-14 entry declaring 10 uncompressed bytes but 100
    // compressed bytes. The payload is never decoded.
    let payload = vec![0x5au8; 100];
    let bytes = raw_zip("noise.bin", 14, 10, payload.len() as u32, &payload);

    let options = DiffOptions {
        max_file_bytes: 50,
        ..DiffOptions::default()
    };
    let engine = DiffEngine::new(options);

    // The declared uncompressed size (10) passes the limit; only the bound on
    // the compressed stream (100 > 50) can reject the entry.
    let mut ctx = Ctx::default();
    let stream = engine
        .open_zip_stream(&bytes, "noise.zip", &mut ctx)
        .unwrap();
    let data = stream.read("noise.bin", &mut ctx).unwrap();
    assert!(data.is_none());
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("more compressed bytes than the detailed-diff limit")),
        "{:?}",
        ctx.warnings
    );
}

/// Builds a one-entry ZIP with arbitrary header fields. Both headers are
/// consistent, so the `zip` reader accepts the file.
fn raw_zip(
    name: &str,
    method: u16,
    declared_size: u32,
    compressed_size: u32,
    data: &[u8],
) -> Vec<u8> {
    raw_zip_with_comment(name, method, declared_size, compressed_size, data, b"")
}

fn raw_zip_with_comment(
    name: &str,
    method: u16,
    declared_size: u32,
    compressed_size: u32,
    data: &[u8],
    comment: &[u8],
) -> Vec<u8> {
    let name = name.as_bytes();
    let mut crc = flate2::Crc::new();
    crc.update(data);
    let crc = crc.sum();
    let mut bytes = Vec::new();
    // Local file header.
    bytes.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    bytes.extend_from_slice(&63u16.to_le_bytes()); // version needed (LZMA)
    bytes.extend_from_slice(&0u16.to_le_bytes()); // general purpose flags
    bytes.extend_from_slice(&method.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes()); // modification time
    bytes.extend_from_slice(&0x0021u16.to_le_bytes()); // modification date
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes.extend_from_slice(&compressed_size.to_le_bytes());
    bytes.extend_from_slice(&declared_size.to_le_bytes());
    bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes()); // extra field length
    bytes.extend_from_slice(name);
    bytes.extend_from_slice(data);
    // Central directory header.
    let directory_offset = bytes.len() as u32;
    bytes.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    bytes.extend_from_slice(&63u16.to_le_bytes()); // version made by
    bytes.extend_from_slice(&63u16.to_le_bytes()); // version needed
    bytes.extend_from_slice(&0u16.to_le_bytes()); // general purpose flags
    bytes.extend_from_slice(&method.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes()); // modification time
    bytes.extend_from_slice(&0x0021u16.to_le_bytes()); // modification date
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes.extend_from_slice(&compressed_size.to_le_bytes());
    bytes.extend_from_slice(&declared_size.to_le_bytes());
    bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes()); // extra field length
    bytes.extend_from_slice(&0u16.to_le_bytes()); // comment length
    bytes.extend_from_slice(&0u16.to_le_bytes()); // disk number start
    bytes.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
    bytes.extend_from_slice(&0u32.to_le_bytes()); // external attributes
    bytes.extend_from_slice(&0u32.to_le_bytes()); // local header offset
    bytes.extend_from_slice(name);
    let directory_size = bytes.len() as u32 - directory_offset;
    // End of central directory.
    bytes.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes()); // disk number
    bytes.extend_from_slice(&0u16.to_le_bytes()); // central directory disk
    bytes.extend_from_slice(&1u16.to_le_bytes()); // entries on this disk
    bytes.extend_from_slice(&1u16.to_le_bytes()); // total entries
    bytes.extend_from_slice(&directory_size.to_le_bytes());
    bytes.extend_from_slice(&directory_offset.to_le_bytes());
    bytes.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    bytes.extend_from_slice(comment);
    bytes
}

#[test]
fn resource_budget_charges_atomically_and_latches() {
    let budget = ResourceBudget::new(100);
    assert!(budget.charge(60));
    assert_eq!(budget.expanded_bytes(), 60);
    assert!(!budget.is_exhausted());

    // 60 + 50 exceeds the cap: the charge is rejected and nothing is counted.
    assert!(!budget.charge(50));
    assert_eq!(budget.expanded_bytes(), 60);

    // Charging exactly to the cap is allowed; exhaustion is announced once and
    // then blocks every further charge.
    assert!(budget.charge(40));
    assert_eq!(budget.expanded_bytes(), 100);
    assert!(!budget.is_exhausted());
    assert!(budget.announce_exhaustion());
    assert!(budget.is_exhausted());
    assert!(!budget.announce_exhaustion());
    assert!(!budget.charge(1));
    assert_eq!(budget.expanded_bytes(), 100);
}

#[test]
fn resource_budget_reservations_are_atomic_and_return_unused_bytes() {
    let budget = ResourceBudget::new(100);
    let mut first = budget.reserve(60).expect("reservation");
    assert_eq!(first.reserved(), 60);
    assert_eq!(budget.expanded_bytes(), 60);

    // A second reservation that would exceed the cap is rejected without
    // changing the committed total.
    assert!(budget.reserve(50).is_none());
    assert_eq!(budget.expanded_bytes(), 60);

    // Settling to the actual size returns the unused part of the reservation.
    assert!(first.record(25));
    assert!(!first.record(40));
    drop(first);
    assert_eq!(budget.expanded_bytes(), 25);

    let second = budget.reserve(75).expect("reservation");
    assert_eq!(budget.expanded_bytes(), 100);
    drop(second);
    assert_eq!(budget.expanded_bytes(), 25);

    let third = budget.reserve(75).expect("reservation");
    assert!(budget.reserve(1).is_none());
    drop(third);
    assert_eq!(budget.expanded_bytes(), 25);
}

fn binary_entry(name: &str, differing_bytes: u64) -> DiffNode {
    DiffNode::new(
        name,
        DiffStatus::Different,
        DiffBody::Binary(BinaryDiff {
            left_len: 100,
            right_len: 100,
            differing_bytes,
            first_difference: (differing_bytes > 0).then_some(0),
            rows: Vec::new(),
            tail: None,
            truncated: false,
        }),
    )
}

fn one_sided_entry(name: &str) -> DiffNode {
    DiffNode::new(
        name,
        DiffStatus::Different,
        DiffBody::OneSided(OneSidedInfo {
            side: PresenceSide::RightOnly,
            kind: FileKind::Text,
            size: 10,
        }),
    )
}

#[test]
fn container_verdict_uses_content_ratios_instead_of_entry_count() {
    let archive = DiffNode::new(
        "archive",
        DiffStatus::Different,
        DiffBody::Archive(ArchiveDiff {
            format: "zip".to_string(),
            entries: vec![
                binary_entry("a.bin", 10),
                binary_entry("b.bin", 10),
                one_sided_entry("new.txt"),
            ],
            total_entries: 3,
            truncated: false,
        }),
    );
    // 10%, 10%, and a one-sided entry average to 40%, not 100%.
    assert!(!is_completely_different(&archive));

    let directory = DiffNode::new(
        "directory",
        DiffStatus::Different,
        DiffBody::Directory(DirectoryDiff {
            entries: vec![binary_entry("a.bin", 10), binary_entry("b.bin", 10)],
            total_entries: 2,
            truncated: false,
        }),
    );
    assert!(!is_completely_different(&directory));
}

#[test]
fn container_verdict_still_detects_full_replacement() {
    let archive = DiffNode::new(
        "archive",
        DiffStatus::Different,
        DiffBody::Archive(ArchiveDiff {
            format: "zip".to_string(),
            entries: vec![binary_entry("a.bin", 100), one_sided_entry("new.txt")],
            total_entries: 2,
            truncated: false,
        }),
    );
    assert!(is_completely_different(&archive));
}

#[test]
fn cab_reader_stops_when_the_expanded_budget_is_spent() {
    let bytes = fs::read(fixture("cab/old.cab")).unwrap();
    let mut ctx = Ctx {
        budget: Arc::new(ResourceBudget::new(1)),
        ..Ctx::default()
    };

    let entries = DiffEngine::new(DiffOptions::default())
        .read_cab_entries(&bytes, "old.cab", &mut ctx)
        .unwrap();
    assert!(entries.is_empty(), "{:?}", entries.keys());
    assert!(ctx.omitted > 0);
    assert!(ctx.budget.is_exhausted());
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("expanded-bytes budget exhausted")),
        "{:?}",
        ctx.warnings
    );
}

#[test]
fn parser_registry_dispatches_by_kind_and_has_no_duplicates() {
    let mut seen: Vec<(FileKind, &'static str)> = Vec::new();
    for parser in parser_registry() {
        for kind in parser.kinds() {
            assert!(
                seen.iter().all(|(seen_kind, _)| seen_kind != kind),
                "{} is registered by two parsers",
                kind.label()
            );
            seen.push((*kind, parser.name()));
        }
    }
    assert_eq!(parser_for(FileKind::Text).unwrap().name(), "text");
    assert_eq!(parser_for(FileKind::Json).unwrap().name(), "structured");
    assert_eq!(parser_for(FileKind::Zip).unwrap().name(), "archive");
    assert_eq!(parser_for(FileKind::Gzip).unwrap().name(), "compression");
    assert_eq!(parser_for(FileKind::Csv).unwrap().name(), "table");
    assert_eq!(parser_for(FileKind::Xlsx).unwrap().name(), "workbook");
    assert_eq!(parser_for(FileKind::Pdf).unwrap().name(), "document");
    assert_eq!(parser_for(FileKind::Notebook).unwrap().name(), "notebook");
    assert_eq!(parser_for(FileKind::Dex).unwrap().name(), "dex");
    assert_eq!(parser_for(FileKind::Binary).unwrap().name(), "binary");
    // Kinds without a dedicated parser fall back to binary in the dispatcher.
    assert!(parser_for(FileKind::Video).is_none());
    assert!(parser_for(FileKind::GitHistory).is_none());
}

#[test]
fn inflight_gate_accounts_and_releases_footprints() {
    let gate = InflightGate::new(100);
    let first = gate.acquire(60);
    assert_eq!(first.footprint, 60);
    let second = gate.acquire(40);
    assert_eq!(second.footprint, 40);
    // Releasing frees the whole budget for the next task.
    drop(first);
    drop(second);
    let third = gate.acquire(100);
    assert_eq!(third.footprint, 100);
    drop(third);
    // A single task larger than the budget is clamped instead of deadlocking.
    let clamped = gate.acquire(500);
    assert_eq!(clamped.footprint, 100);
    drop(clamped);
    // A disabled gate accounts nothing.
    let disabled = InflightGate::new(0);
    let free = disabled.acquire(1_000);
    assert_eq!(free.footprint, 0);
}

#[test]
fn inflight_gate_blocks_until_a_permit_is_released() {
    let gate = Arc::new(InflightGate::new(100));
    let held = gate.acquire(80);

    let entered = Arc::new(AtomicBool::new(false));
    let waiter_entered = entered.clone();
    let waiter_gate = gate.clone();
    let waiter = std::thread::spawn(move || {
        waiter_entered.store(true, Ordering::Relaxed);
        let permit = waiter_gate.acquire(30);
        permit.footprint
    });

    while !entered.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The waiter fits only while the first permit is held; give it a moment to
    // prove it is parked, then release and let it through.
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(!waiter.is_finished());
    drop(held);
    assert_eq!(waiter.join().unwrap(), 30);
}

fn compress_gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn compress_bzip2(data: &[u8]) -> Vec<u8> {
    let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn compress_xz(data: &[u8]) -> Vec<u8> {
    let mut encoder = liblzma::write::XzEncoder::new(Vec::new(), 1);
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn decompressed_data(decompressed: Decompressed) -> Vec<u8> {
    match decompressed {
        Decompressed::Data(data) => data,
        Decompressed::Limit => panic!("decompression hit a limit"),
        Decompressed::Invalid => panic!("decompression fell back as invalid"),
    }
}

fn test_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, *data).unwrap();
    }
    builder.into_inner().unwrap()
}

#[test]
fn concatenated_compressed_streams_decode_all_members() {
    let engine = DiffEngine::new(DiffOptions::default());
    let mut ctx = Ctx::default();

    let gzip_members = [compress_gzip(b"alpha\n"), compress_gzip(b"beta\n")].concat();
    assert_eq!(
        decompressed_data(engine.decompress_gzip(&gzip_members, "multi.gz", &mut ctx)),
        &b"alpha\nbeta\n"[..]
    );

    let bzip2_members = [compress_bzip2(b"alpha\n"), compress_bzip2(b"beta\n")].concat();
    assert_eq!(
        decompressed_data(engine.decompress_bzip2(&bzip2_members, "multi.bz2", &mut ctx)),
        &b"alpha\nbeta\n"[..]
    );

    let xz_members = [compress_xz(b"alpha\n"), compress_xz(b"beta\n")].concat();
    assert_eq!(
        decompressed_data(engine.decompress_xz(&xz_members, "multi.xz", &mut ctx)),
        &b"alpha\nbeta\n"[..]
    );
}

#[test]
fn multi_member_compressed_tar_reads_every_entry() {
    let tar = test_tar(&[("a.txt", b"alpha\n"), ("b.txt", b"beta\n")]);
    let split = tar.len() / 2;
    let gz = [compress_gzip(&tar[..split]), compress_gzip(&tar[split..])].concat();
    let engine = DiffEngine::new(DiffOptions::default());
    let mut ctx = Ctx::default();
    let entries = engine
        .read_tar_entries(&gz, "split.tar.gz", &mut ctx)
        .unwrap();
    assert_eq!(
        entries.get("a.txt").map(Vec::as_slice),
        Some(&b"alpha\n"[..])
    );
    assert_eq!(
        entries.get("b.txt").map(Vec::as_slice),
        Some(&b"beta\n"[..])
    );
}

#[test]
fn truncated_compressed_tar_is_marked_incomplete() {
    let payload: Vec<u8> = (0..2048).map(|index| (index * 37 % 251) as u8).collect();
    let tar = test_tar(&[("one.bin", &payload), ("two.bin", &payload)]);
    let mut gz = compress_gzip(&tar);
    // Drop the gzip trailer: every entry still decodes, but the stream no
    // longer ends with a valid checksum/length footer.
    gz.truncate(gz.len() - 4);
    let engine = DiffEngine::new(DiffOptions::default());
    let mut ctx = Ctx::default();
    let entries = engine
        .read_tar_entries(&gz, "cut.tar.gz", &mut ctx)
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert!(ctx.omitted > 0, "warnings: {:?}", ctx.warnings);
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("cannot finish reading tar stream")),
        "{:?}",
        ctx.warnings
    );
}

fn pad4(bytes: &mut Vec<u8>) {
    while bytes.len() & 3 != 0 {
        bytes.push(0);
    }
}

fn cpio_entry(name: &str, mode: u32, ino: u32, nlink: u32, data: &[u8]) -> Vec<u8> {
    let namesize = name.len() + 1;
    let mut out = format!(
        "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
        ino,
        mode,
        0u32,
        0u32,
        nlink,
        0u32,
        data.len() as u32,
        0u32,
        0u32,
        0u32,
        0u32,
        namesize as u32,
        0u32
    )
    .into_bytes();
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    pad4(&mut out);
    out.extend_from_slice(data);
    pad4(&mut out);
    out
}

fn cpio_archive(entries: &[(&str, u32, u32, u32, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, mode, ino, nlink, data) in entries {
        out.extend_from_slice(&cpio_entry(name, *mode, *ino, *nlink, data));
    }
    out.extend_from_slice(&cpio_entry("TRAILER!!!", 0, 0, 1, b""));
    out
}

#[test]
fn cpio_compares_symlinks_and_hardlinked_payloads() {
    let left = cpio_archive(&[
        ("bin/tool", 0o100755, 1, 1, b"same\n"),
        ("link", 0o120777, 2, 1, b"bin/tool"),
        ("hard-a", 0o100644, 3, 2, b"old shared\n"),
        ("hard-b", 0o100644, 3, 2, b""),
    ]);
    let right = cpio_archive(&[
        ("bin/tool", 0o100755, 1, 1, b"same\n"),
        ("link", 0o120777, 2, 1, b"other"),
        ("hard-a", 0o100644, 3, 2, b"new shared\n"),
        ("hard-b", 0o100644, 3, 2, b""),
    ]);
    let mut ctx = Ctx::default();
    let node = DiffEngine::new(DiffOptions::default())
        .compare_cpio_bytes("test.cpio", &left, &right, 0, &mut ctx)
        .unwrap();
    let diff = match node.body {
        DiffBody::Archive(diff) => diff,
        other => panic!("expected archive diff, got {other:?}"),
    };
    assert_eq!(diff.total_entries, 4);
    let status_of = |name: &str| {
        diff.entries
            .iter()
            .find(|entry| entry.label == name)
            .map(|entry| entry.status)
    };
    assert_eq!(status_of("bin/tool"), Some(DiffStatus::Equal));
    assert_eq!(status_of("link"), Some(DiffStatus::Different));
    assert_eq!(status_of("hard-a"), Some(DiffStatus::Different));
    assert_eq!(status_of("hard-b"), Some(DiffStatus::Different));
}

#[test]
fn zip_comment_entry_does_not_shadow_real_member() {
    let payload: &[u8] = b"real payload\n";
    let bytes = raw_zip_with_comment(
        ZIP_COMMENT_ENTRY,
        0,
        payload.len() as u32,
        payload.len() as u32,
        payload,
        b"archive comment",
    );
    let engine = DiffEngine::new(DiffOptions::default());
    let mut ctx = Ctx::default();
    let stream = engine
        .open_zip_stream(&bytes, "comment.zip", &mut ctx)
        .unwrap();
    assert!(stream.contains(ZIP_COMMENT_ENTRY));
    assert_eq!(
        stream.read(ZIP_COMMENT_ENTRY, &mut ctx).unwrap().unwrap(),
        payload
    );
    let comment_key = stream
        .names()
        .into_iter()
        .find(|name| *name != ZIP_COMMENT_ENTRY)
        .expect("synthetic comment entry")
        .to_string();
    assert_eq!(
        stream.read(&comment_key, &mut ctx).unwrap().unwrap(),
        &b"archive comment"[..]
    );
}

#[test]
fn archive_entry_paths_are_normalized() {
    let bytes = raw_zip("./dir\\file.txt", 0, 5, 5, b"hello");
    let engine = DiffEngine::new(DiffOptions::default());
    let mut ctx = Ctx::default();
    let stream = engine
        .open_zip_stream(&bytes, "paths.zip", &mut ctx)
        .unwrap();
    assert_eq!(stream.names(), vec!["dir/file.txt"]);
    assert_eq!(
        stream.read("dir/file.txt", &mut ctx).unwrap().unwrap(),
        &b"hello"[..]
    );

    let cab = fs::read(fixture("cab/old.cab")).unwrap();
    let entries = engine.read_cab_entries(&cab, "old.cab", &mut ctx).unwrap();
    assert!(entries.contains_key("data.txt"), "{:?}", entries.keys());
    assert!(entries.contains_key("keep.txt"), "{:?}", entries.keys());
}

fn ar_member(name: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
        name,
        0,
        0,
        0,
        "100644",
        data.len()
    )
    .into_bytes();
    assert_eq!(out.len(), 60);
    out.extend_from_slice(data);
    if data.len() & 1 == 1 {
        out.push(b'\n');
    }
    out
}

#[test]
fn ar_skips_gnu_64bit_symbol_table() {
    let mut bytes = b"!<arch>\n".to_vec();
    bytes.extend_from_slice(&ar_member("/SYM64/", &[1, 2, 3, 4, 5, 6, 7, 8]));
    bytes.extend_from_slice(&ar_member("real.txt/", b"payload"));
    let engine = DiffEngine::new(DiffOptions::default());
    let mut ctx = Ctx::default();
    let stream = engine.open_ar_stream(&bytes, "lib.a", &mut ctx).unwrap();
    assert_eq!(stream.names(), vec!["real.txt"]);
    assert_eq!(
        stream.read("real.txt", &mut ctx).unwrap().unwrap(),
        &b"payload"[..]
    );
}

fn compress_xar_toc(toc_xml: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(toc_xml).unwrap();
    encoder.finish().unwrap()
}

fn xar_archive_compressed(
    toc_xml_len: usize,
    toc_compressed: &[u8],
    checksum_alg: u32,
    heap: &[u8],
) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"xar!");
    bytes.extend_from_slice(&28u16.to_be_bytes());
    bytes.extend_from_slice(&1u16.to_be_bytes());
    bytes.extend_from_slice(&(toc_compressed.len() as u64).to_be_bytes());
    bytes.extend_from_slice(&(toc_xml_len as u64).to_be_bytes());
    bytes.extend_from_slice(&checksum_alg.to_be_bytes());
    bytes.extend_from_slice(toc_compressed);
    bytes.extend_from_slice(heap);
    bytes
}

fn xar_archive(toc_xml: &[u8], heap: &[u8]) -> Vec<u8> {
    let toc = compress_xar_toc(toc_xml);
    xar_archive_compressed(toc_xml.len(), &toc, 0, heap)
}

#[test]
fn xar_ignores_nested_attribute_metadata_fields() {
    let toc = br#"<?xml version="1.0" encoding="UTF-8"?>
<xar><toc><file id="1"><name>real.txt</name><type>file</type>
<data><length>5</length><offset>0</offset><size>5</size><encoding style="application/octet-stream"/></data>
<ea id="2"><name>com.apple.attr</name><data><length>0</length><offset>0</offset><size>0</size><encoding style="application/octet-stream"/></data></ea>
</file></toc></xar>"#;
    let bytes = xar_archive(toc, b"hello");
    let engine = DiffEngine::new(DiffOptions::default());
    let mut ctx = Ctx::default();
    let entries = engine
        .read_xar_entries(&bytes, "attrs.xar", &mut ctx)
        .unwrap();
    assert_eq!(entries.len(), 1, "{:?}", entries.keys());
    assert_eq!(
        entries.get("real.txt").map(Vec::as_slice),
        Some(&b"hello"[..])
    );
}

#[test]
fn xar_validates_toc_checksums_for_standard_algorithms() {
    assert_eq!(
        hex_bytes(&md5_digest(b"abc")),
        "900150983cd24fb0d6963f7d28e17f72"
    );
    let engine = DiffEngine::new(DiffOptions::default());
    for (alg, style, size) in [
        (1u32, "sha1", 20usize),
        (2, "md5", 16),
        (3, "sha256", 32),
        (4, "sha512", 64),
    ] {
        let toc = format!(
            r#"<?xml version="1.0"?><xar><toc><checksum style="{style}"><offset>0</offset><size>{size}</size></checksum><file id="1"><name>real.txt</name><type>file</type><data><length>5</length><offset>{size}</offset><size>5</size><encoding style="application/octet-stream"/></data></file></toc></xar>"#
        );
        let compressed = compress_xar_toc(toc.as_bytes());
        let digest = XarDigest::from_header(alg)
            .unwrap()
            .unwrap()
            .digest(&compressed);
        assert_eq!(digest.len(), size);
        let mut heap = digest.clone();
        heap.extend_from_slice(b"hello");
        let bytes = xar_archive_compressed(toc.len(), &compressed, alg, &heap);
        let mut ctx = Ctx::default();
        let entries = engine
            .read_xar_entries(&bytes, "checksum.xar", &mut ctx)
            .unwrap();
        assert_eq!(
            entries.get("real.txt").map(Vec::as_slice),
            Some(&b"hello"[..]),
            "{style}"
        );

        let mut corrupted_heap = heap.clone();
        corrupted_heap[0] ^= 0xff;
        let corrupted = xar_archive_compressed(toc.len(), &compressed, alg, &corrupted_heap);
        let mut ctx = Ctx::default();
        let error = engine
            .read_xar_entries(&corrupted, "checksum.xar", &mut ctx)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("table of contents checksum mismatch"),
            "{style}: {error}"
        );
    }
}

#[test]
fn xar_rejects_bounds_trailing_data_bad_fields_and_duplicates() {
    let engine = DiffEngine::new(DiffOptions::default());
    let toc = br#"<?xml version="1.0"?><xar><toc><checksum style="none"/><file id="1"><name>real.txt</name><type>file</type><data><length>5</length><offset>0</offset><size>5</size><encoding style="application/octet-stream"/></data></file></toc></xar>"#;

    // Trailing bytes after the compressed TOC stream.
    let compressed = compress_xar_toc(toc);
    let mut extended = compressed.clone();
    extended.push(0xaa);
    let bytes = xar_archive_compressed(toc.len(), &extended, 0, b"hello");
    let mut ctx = Ctx::default();
    let error = engine
        .read_xar_entries(&bytes, "trailing-toc.xar", &mut ctx)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("trailing data after compressed table of contents"),
        "{error}"
    );

    // Trailing bytes after the heap.
    let bytes = xar_archive(toc, b"helloJUNK");
    let mut ctx = Ctx::default();
    let error = engine
        .read_xar_entries(&bytes, "trailing-heap.xar", &mut ctx)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("trailing data after heap payloads"),
        "{error}"
    );

    // Payload offsets beyond the heap.
    let out_of_bounds = br#"<?xml version="1.0"?><xar><toc><checksum style="none"/><file id="1"><name>real.txt</name><type>file</type><data><length>5</length><offset>100</offset><size>5</size><encoding style="application/octet-stream"/></data></file></toc></xar>"#;
    let bytes = xar_archive(out_of_bounds, b"hello");
    let mut ctx = Ctx::default();
    let error = engine
        .read_xar_entries(&bytes, "offset.xar", &mut ctx)
        .unwrap_err();
    assert!(error.to_string().contains("truncated heap data"), "{error}");

    // Invalid numeric TOC fields are errors rather than silently becoming 0.
    let bad_field = br#"<?xml version="1.0"?><xar><toc><checksum style="none"/><file id="1"><name>real.txt</name><type>file</type><data><length>oops</length><offset>0</offset><size>5</size><encoding style="application/octet-stream"/></data></file></toc></xar>"#;
    let bytes = xar_archive(bad_field, b"hello");
    let mut ctx = Ctx::default();
    let error = engine
        .read_xar_entries(&bytes, "bad-field.xar", &mut ctx)
        .unwrap_err();
    assert!(
        error.to_string().contains("invalid length field"),
        "{error}"
    );

    // Duplicate paths keep the last entry and emit a warning.
    let duplicate = br#"<?xml version="1.0"?><xar><toc><checksum style="none"/><file id="1"><name>dup.txt</name><type>file</type><data><length>5</length><offset>0</offset><size>5</size><encoding style="application/octet-stream"/></data></file><file id="2"><name>dup.txt</name><type>file</type><data><length>6</length><offset>5</offset><size>6</size><encoding style="application/octet-stream"/></data></file></toc></xar>"#;
    let bytes = xar_archive(duplicate, b"firstsecond");
    let mut ctx = Ctx::default();
    let entries = engine
        .read_xar_entries(&bytes, "duplicate.xar", &mut ctx)
        .unwrap();
    assert_eq!(
        entries.get("dup.txt").map(Vec::as_slice),
        Some(&b"second"[..])
    );
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("duplicate archive entry name dup.txt")),
        "{:?}",
        ctx.warnings
    );

    // Unsupported header versions are rejected.
    let mut bytes = xar_archive(toc, b"hello");
    bytes[6..8].copy_from_slice(&2u16.to_be_bytes());
    let mut ctx = Ctx::default();
    let error = engine
        .read_xar_entries(&bytes, "version.xar", &mut ctx)
        .unwrap_err();
    assert!(
        error.to_string().contains("unsupported header version 2"),
        "{error}"
    );

    // Duplicate XML attributes are rejected instead of silently taking the
    // first value (both on elements whose attributes drive parsing and on
    // unrelated metadata attributes).
    let duplicate_attribute = br#"<?xml version="1.0"?><xar><toc><checksum style="none"/><file id="1"><name>real.txt</name><type>file</type><data><length>5</length><offset>0</offset><size>5</size><encoding style="application/octet-stream" style="application/x-gzip"/></data></file></toc></xar>"#;
    let bytes = xar_archive(duplicate_attribute, b"hello");
    let mut ctx = Ctx::default();
    let error = engine
        .read_xar_entries(&bytes, "duplicate-attribute.xar", &mut ctx)
        .unwrap_err();
    assert!(
        error.to_string().contains("duplicate attribute 'style'"),
        "{error}"
    );

    let duplicate_unknown_attribute = br#"<?xml version="1.0"?><xar><toc><checksum style="none"/><file id="1" id="2"><name>real.txt</name><type>file</type><data><length>5</length><offset>0</offset><size>5</size><encoding style="application/octet-stream"/></data></file></toc></xar>"#;
    let bytes = xar_archive(duplicate_unknown_attribute, b"hello");
    let mut ctx = Ctx::default();
    let error = engine
        .read_xar_entries(&bytes, "duplicate-id.xar", &mut ctx)
        .unwrap_err();
    assert!(
        error.to_string().contains("duplicate attribute 'id'"),
        "{error}"
    );
}

#[test]
fn xar_validates_payload_checksums_and_compressed_trailing_data() {
    let engine = DiffEngine::new(DiffOptions::default());
    let sha1_raw = hex_bytes(&crate::diff::git_index::sha1_digest(b"hello"));
    let sha1_extracted = sha1_raw.clone();
    let make_toc = |archived: &str, extracted: &str| {
        format!(
            r#"<?xml version="1.0"?><xar><toc><checksum style="none"/><file id="1"><name>real.txt</name><type>file</type><data><length>5</length><offset>0</offset><size>5</size><encoding style="application/octet-stream"/><archived-checksum style="sha1">{archived}</archived-checksum><extracted-checksum style="sha1">{extracted}</extracted-checksum></data></file></toc></xar>"#
        )
    };
    let valid_toc = make_toc(&sha1_raw, &sha1_extracted);
    let bytes = xar_archive(valid_toc.as_bytes(), b"hello");
    let mut ctx = Ctx::default();
    let entries = engine
        .read_xar_entries(&bytes, "payload-checksum.xar", &mut ctx)
        .unwrap();
    assert_eq!(
        entries.get("real.txt").map(Vec::as_slice),
        Some(&b"hello"[..])
    );

    let bad_toc = make_toc(&"0".repeat(40), &sha1_extracted);
    let bytes = xar_archive(bad_toc.as_bytes(), b"hello");
    let mut ctx = Ctx::default();
    let error = engine
        .read_xar_entries(&bytes, "payload-checksum.xar", &mut ctx)
        .unwrap_err();
    assert!(
        error.to_string().contains("archived checksum mismatch"),
        "{error}"
    );

    let bad_extracted = make_toc(&sha1_raw, &"1".repeat(40));
    let bytes = xar_archive(bad_extracted.as_bytes(), b"hello");
    let mut ctx = Ctx::default();
    let error = engine
        .read_xar_entries(&bytes, "payload-checksum.xar", &mut ctx)
        .unwrap_err();
    assert!(
        error.to_string().contains("extracted checksum mismatch"),
        "{error}"
    );

    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(b"hello").unwrap();
    let mut compressed = encoder.finish().unwrap();
    let stored_length = compressed.len() + 1;
    compressed.push(0xbb);
    let trailing_toc = format!(
        r#"<?xml version="1.0"?><xar><toc><checksum style="none"/><file id="1"><name>z.txt</name><type>file</type><data><length>{stored_length}</length><offset>0</offset><size>5</size><encoding style="application/x-gzip"/></data></file></toc></xar>"#
    );
    let bytes = xar_archive(trailing_toc.as_bytes(), &compressed);
    let mut ctx = Ctx::default();
    let error = engine
        .read_xar_entries(&bytes, "trailing-payload.xar", &mut ctx)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("trailing data after compressed payload"),
        "{error}"
    );
}

fn collect_fixture_files(dir: &std::path::Path, output: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_fixture_files(&path, output);
        } else if path.is_file() {
            output.push(path);
        }
    }
}

#[test]
fn corrupted_fixture_corpus_never_escapes_parser_panics() {
    // One representative file per fixture directory and extension keeps the
    // corpus broad without multiplying runtime for equivalent parsers.
    let mut files = Vec::new();
    collect_fixture_files(&fixture(""), &mut files);
    let mut representatives: BTreeMap<(String, String), std::path::PathBuf> = BTreeMap::new();
    for path in files {
        let Some(metadata) = std::fs::metadata(&path).ok() else {
            continue;
        };
        if metadata.len() < 8 || metadata.len() > 1024 * 1024 {
            continue;
        }
        let folder = path
            .parent()
            .and_then(|parent| parent.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let extension = path
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        representatives.entry((folder, extension)).or_insert(path);
    }

    let options = DiffOptions {
        jobs: 1,
        max_depth: 6,
        max_zip_entries: 200,
        max_file_bytes: 2 * 1024 * 1024,
        max_expanded_bytes: 8 * 1024 * 1024,
        ..DiffOptions::default()
    };
    let engine = DiffEngine::new(options);
    let mut failures = Vec::new();
    for path in representatives.into_values() {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.len() < 8 {
            continue;
        }
        let mut mutated = Vec::new();
        // Truncated headers/bodies.
        mutated.push(bytes[..bytes.len() / 2].to_vec());
        mutated.push(bytes[..8.min(bytes.len())].to_vec());
        // Corrupted final byte and mid-body byte.
        let mut flipped = bytes.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0xff;
        mutated.push(flipped);
        let mut flipped = bytes.clone();
        let middle = flipped.len() / 3;
        flipped[middle] ^= 0xff;
        mutated.push(flipped);
        // Truncated payload with a corrupted length-like field near the start.
        let mut header_flip = bytes.clone();
        header_flip[4] ^= 0xff;
        mutated.push(header_flip[..(bytes.len() * 3 / 4).max(8)].to_vec());

        for (case, mutated) in mutated.into_iter().enumerate() {
            let left_kind = detect_bytes(&name, &bytes);
            let right_kind = detect_bytes(&name, &mutated);
            let mut ctx = Ctx {
                budget: Arc::new(ResourceBudget::new(8 * 1024 * 1024)),
                ..Ctx::default()
            };
            let result = engine.compare_bytes_internal(
                &name, &name, &bytes, &mutated, left_kind, right_kind, 0, &mut ctx,
            );
            if let Err(error) = result {
                failures.push(format!(
                    "{} case {case}: compare returned error {error}",
                    path.display()
                ));
            }
            for warning in &ctx.warnings {
                if warning.contains("parser panicked") || warning.contains("comparison panicked") {
                    failures.push(format!("{} case {case}: {warning}", path.display()));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn corrupted_iso_directory_records_are_bounded() {
    let bytes = std::fs::read(fixture("iso/new.iso")).unwrap();
    let mut mutated = bytes.clone();
    mutated[4] ^= 0xff;
    mutated.truncate((bytes.len() * 3 / 4).max(8));
    let engine = DiffEngine::new(DiffOptions {
        jobs: 1,
        max_zip_entries: 200,
        ..DiffOptions::default()
    });
    let mut ctx = Ctx {
        budget: Arc::new(ResourceBudget::new(8 * 1024 * 1024)),
        ..Ctx::default()
    };
    let _ = engine.read_iso_entries(&mutated, "new.iso", &mut ctx);
    assert!(
        ctx.warnings.len() <= 60,
        "warnings must stay bounded: {:?}",
        ctx.warnings
    );
}

#[test]
fn parser_panic_falls_back_to_binary_with_warning() {
    let engine = DiffEngine::new(DiffOptions::default());
    let mut ctx = Ctx::default();
    let node = engine
        .compare_bytes_guarded("broken.bin", b"left", b"right", &mut ctx, "test", |_| {
            panic!("simulated parser panic")
        })
        .unwrap();
    assert_eq!(node.status, DiffStatus::Different);
    assert!(matches!(node.body, DiffBody::Binary(_)), "{:?}", node.body);
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("test parser panicked")),
        "{:?}",
        ctx.warnings
    );
    assert!(ctx.summary.bytes_differing > 0);
}

#[test]
fn worker_panic_becomes_truncated_unsupported_entry() {
    let engine = DiffEngine::new(DiffOptions {
        jobs: 1,
        ..DiffOptions::default()
    });
    let mut ctx = Ctx::default();
    let result = engine
        .compare_entry_sets(
            "dir",
            vec!["panic.bin".to_string()],
            10,
            "directory",
            &mut ctx,
            |_key, _local| -> Result<DiffNode> { panic!("simulated worker panic") },
        )
        .unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].status, DiffStatus::Unsupported);
    assert_eq!(
        result.entries[0].completeness,
        ComparisonCompleteness::Truncated
    );
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("comparison panicked")),
        "{:?}",
        ctx.warnings
    );
    assert_eq!(ctx.summary.files_compared, 1);
}

#[test]
fn lock_helper_recovers_after_a_poisoned_worker_panic() {
    let mutex = Arc::new(Mutex::new(1usize));
    let worker_mutex = Arc::clone(&mutex);
    std::thread::spawn(move || {
        let _ = crate::panic_guard::catch_silent(|| {
            let _guard = worker_mutex.lock().unwrap();
            panic!("simulated panic while holding lock");
        });
    })
    .join()
    .unwrap();
    assert!(mutex.is_poisoned());
    *lock_unpoisoned(&mutex) = 2;
    assert_eq!(*lock_unpoisoned(&mutex), 2);
}

#[test]
fn archive_readers_handle_unlimited_file_size_setting() {
    let engine = DiffEngine::new(DiffOptions {
        max_file_bytes: u64::MAX,
        ..DiffOptions::default()
    });
    let mut ctx = Ctx::default();
    let zip = raw_zip("a.txt", 0, 5, 5, b"hello");
    let stream = engine
        .open_zip_stream(&zip, "unlimited.zip", &mut ctx)
        .unwrap();
    assert_eq!(
        stream.read("a.txt", &mut ctx).unwrap().unwrap(),
        &b"hello"[..]
    );

    let mut ctx = Ctx::default();
    let tar_gz = compress_gzip(&test_tar(&[("a.txt", b"hello")]));
    let entries = engine
        .read_tar_entries(&tar_gz, "unlimited.tar.gz", &mut ctx)
        .unwrap();
    assert_eq!(entries.get("a.txt").map(Vec::as_slice), Some(&b"hello"[..]));
}

#[test]
fn inflight_gate_handles_limits_near_u64_max() {
    let gate = Arc::new(InflightGate::new(u64::MAX));
    let held = gate.acquire(u64::MAX - 1);
    assert_eq!(held.footprint, u64::MAX - 1);
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter_gate = gate.clone();
    let waiter = std::thread::spawn(move || {
        let permit = waiter_gate.acquire(u64::MAX);
        let _ = tx.send(permit.footprint);
    });
    // The waiter needs the whole budget, so it must block until `held` drops.
    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(50))
            .is_err()
    );
    drop(held);
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
        u64::MAX
    );
    waiter.join().unwrap();
}

#[test]
fn resource_budget_concurrent_reservations_never_exceed_the_cap() {
    let budget = Arc::new(ResourceBudget::new(1_000));
    let max_seen = Arc::new(AtomicU64::new(0));
    let mut threads = Vec::new();
    for worker in 0..8u64 {
        let budget = budget.clone();
        let max_seen = max_seen.clone();
        threads.push(std::thread::spawn(move || {
            for iteration in 0..200u64 {
                let want = ((worker * 37 + iteration * 13) % 200) + 1;
                if let Some(mut reservation) = budget.reserve(want) {
                    let observed = budget.expanded_bytes();
                    max_seen.fetch_max(observed, Ordering::Relaxed);
                    assert!(observed <= 1_000);
                    let actual = want / 2;
                    assert!(reservation.record(actual));
                    drop(reservation);
                    assert!(budget.expanded_bytes() <= 1_000);
                }
            }
        }));
    }
    for thread in threads {
        thread.join().unwrap();
    }
    assert!(max_seen.load(Ordering::Relaxed) > 0);
    assert!(budget.expanded_bytes() <= 1_000);
}

fn zip_bytes_with_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

#[test]
fn zip_duplicate_paths_warn_and_mark_the_archive_incomplete() {
    let left = zip_bytes_with_entries(&[("dup.txt", b"first"), ("./dup.txt", b"second")]);
    let right = zip_bytes_with_entries(&[("dup.txt", b"first"), ("./dup.txt", b"third")]);
    let dir = tempfile::tempdir().unwrap();
    let left_path = dir.path().join("left.zip");
    let right_path = dir.path().join("right.zip");
    fs::write(&left_path, left).unwrap();
    fs::write(&right_path, right).unwrap();

    let report = DiffEngine::new(DiffOptions {
        jobs: 1,
        ..DiffOptions::default()
    })
    .compare(&left_path, &right_path)
    .unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert_eq!(report.completeness, ComparisonCompleteness::Truncated);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("duplicate archive entry name dup.txt")),
        "{:?}",
        report.warnings
    );
}

#[test]
fn archive_duplicate_helper_preserves_last_entry_and_marks_incomplete() {
    let mut entries = BTreeMap::new();
    let mut ctx = Ctx::default();
    insert_archive_entry(
        &mut entries,
        "dir/a.txt".to_string(),
        1,
        "test.7z",
        &mut ctx,
    );
    insert_archive_entry(
        &mut entries,
        "dir/a.txt".to_string(),
        2,
        "test.7z",
        &mut ctx,
    );
    assert_eq!(entries.get("dir/a.txt"), Some(&2));
    assert_eq!(ctx.omitted, 1);
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("duplicate archive entry name dir/a.txt")),
        "{:?}",
        ctx.warnings
    );
}

#[test]
fn zip_and_tar_entries_reserve_expanded_budget_before_reading() {
    let engine = DiffEngine::new(DiffOptions::default());
    let zip = raw_zip("a.txt", 0, 5, 5, b"hello");
    let mut ctx = Ctx {
        budget: Arc::new(ResourceBudget::new(4)),
        ..Ctx::default()
    };
    let stream = engine
        .open_zip_stream(&zip, "budget.zip", &mut ctx)
        .unwrap();
    assert!(stream.read("a.txt", &mut ctx).unwrap().is_none());
    assert_eq!(ctx.budget.expanded_bytes(), 0);
    assert!(ctx.omitted > 0);
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("expanded-bytes budget exhausted")),
        "{:?}",
        ctx.warnings
    );

    let mut exact_ctx = Ctx {
        budget: Arc::new(ResourceBudget::new(5)),
        ..Ctx::default()
    };
    let stream = engine
        .open_zip_stream(&zip, "exact.zip", &mut exact_ctx)
        .unwrap();
    assert_eq!(
        stream.read("a.txt", &mut exact_ctx).unwrap().unwrap(),
        b"hello"
    );
    assert_eq!(exact_ctx.budget.expanded_bytes(), 5);
    // Re-reading an already charged entry must not charge it twice.
    assert_eq!(
        stream.read("a.txt", &mut exact_ctx).unwrap().unwrap(),
        b"hello"
    );
    assert_eq!(exact_ctx.budget.expanded_bytes(), 5);

    let tar = test_tar(&[("a.txt", b"hello")]);
    let mut tar_ctx = Ctx {
        budget: Arc::new(ResourceBudget::new(4)),
        ..Ctx::default()
    };
    let entries = engine
        .read_tar_entries(&tar, "budget.tar", &mut tar_ctx)
        .unwrap();
    assert!(entries.is_empty());
    assert_eq!(tar_ctx.budget.expanded_bytes(), 0);
    assert!(tar_ctx.omitted > 0);
}

#[test]
fn streaming_decompression_charges_budget_before_growing_output() {
    let engine = DiffEngine::new(DiffOptions::default());
    let data = vec![b'x'; 300 * 1024];
    let gzip = compress_gzip(&data);
    let mut ctx = Ctx {
        budget: Arc::new(ResourceBudget::new(100 * 1024)),
        ..Ctx::default()
    };
    let result = engine.decompress_gzip(&gzip, "large.gz", &mut ctx);
    assert!(matches!(result, Decompressed::Limit));
    assert!(ctx.budget.expanded_bytes() <= 100 * 1024);
    assert!(ctx.omitted > 0);
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("expanded-bytes budget exhausted")),
        "{:?}",
        ctx.warnings
    );
}

fn seven_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = sevenz_rust::SevenZWriter::new(cursor).unwrap();
    writer.set_encrypt_header(false);
    for (name, data) in entries {
        let mut entry = sevenz_rust::SevenZArchiveEntry::new();
        entry.name = (*name).to_string();
        entry.has_stream = true;
        writer
            .push_archive_entry(entry, Some(std::io::Cursor::new(data.to_vec())))
            .unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn seven_zip_duplicate_entries_mark_the_archive_incomplete() {
    let bytes = seven_zip_bytes(&[("dup.txt", b"first"), ("./dup.txt", b"second")]);
    let engine = DiffEngine::new(DiffOptions::default());
    let mut ctx = Ctx::default();
    let entries = engine.read_7z_entries(&bytes, "dup.7z", &mut ctx).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries.get("dup.txt").map(Vec::as_slice),
        Some(&b"second"[..])
    );
    assert_eq!(ctx.omitted, 1);
    assert!(
        ctx.warnings
            .iter()
            .any(|warning| warning.contains("duplicate archive entry name dup.txt")),
        "{:?}",
        ctx.warnings
    );
}

#[test]
fn parallel_seven_zip_budget_results_are_deterministic_across_jobs() {
    let names: Vec<String> = (0..8).map(|index| format!("f{index:02}.txt")).collect();
    let left_values: Vec<Vec<u8>> = (0..8)
        .map(|index| format!("{index:02}:{}", "x".repeat(125)).into_bytes())
        .collect();
    let right_values: Vec<Vec<u8>> = (0..8)
        .map(|index| format!("{index:02}:{}y", "x".repeat(124)).into_bytes())
        .collect();
    assert!(left_values.iter().all(|value| value.len() == 128));
    assert!(right_values.iter().all(|value| value.len() == 128));
    let left_refs: Vec<(&str, &[u8])> = names
        .iter()
        .zip(&left_values)
        .map(|(name, value)| (name.as_str(), value.as_slice()))
        .collect();
    let right_refs: Vec<(&str, &[u8])> = names
        .iter()
        .zip(&right_values)
        .map(|(name, value)| (name.as_str(), value.as_slice()))
        .collect();
    let left = seven_zip_bytes(&left_refs);
    let right = seven_zip_bytes(&right_refs);

    // Combined declared size is 2 * 8 * 128 = 2048 bytes. Tight budgets force
    // the sequential fallback; budgets at/above the total exercise the
    // reserved parallel path. Both must match jobs=1 exactly.
    for budget in [600u64, 1024, 1280, 2048, 4096] {
        let run = |jobs: usize| {
            let engine = DiffEngine::new(DiffOptions {
                jobs,
                max_zip_entries: 100,
                max_expanded_bytes: budget,
                ..DiffOptions::default()
            });
            let mut ctx = Ctx {
                budget: Arc::new(ResourceBudget::new(budget)),
                ..Ctx::default()
            };
            let node = engine
                .compare_bytes_internal(
                    "a.7z",
                    "b.7z",
                    &left,
                    &right,
                    FileKind::SevenZip,
                    FileKind::SevenZip,
                    0,
                    &mut ctx,
                )
                .unwrap();
            (node, ctx.warnings, ctx.omitted, ctx.budget.expanded_bytes())
        };
        let sequential = run(1);
        let parallel = run(4);
        assert_eq!(
            serde_json::to_value(&parallel.0).unwrap(),
            serde_json::to_value(&sequential.0).unwrap(),
            "budget {budget}"
        );
        assert_eq!(parallel.1, sequential.1, "budget {budget}");
        assert_eq!(parallel.2, sequential.2, "budget {budget}");
        assert_eq!(parallel.3, sequential.3, "budget {budget}");
    }
}

#[test]
fn hash_mode_compares_only_sha_values_for_files_and_directories() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.bin");
    let right = dir.path().join("right.bin");
    let different = dir.path().join("different.bin");
    fs::write(&left, b"hello").unwrap();
    fs::write(&right, b"hello").unwrap();
    fs::write(&different, b"hello world").unwrap();

    let sha256 = DiffEngine::new(DiffOptions {
        hash_algorithm: Some(HashAlgorithm::Sha256),
        ..DiffOptions::default()
    });
    let equal = sha256.compare(&left, &right).unwrap();
    assert_eq!(equal.status, DiffStatus::Equal);
    let expected = hex_bytes(&Sha256::digest(b"hello"));
    match &equal.root.body {
        DiffBody::Hash(diff) => {
            assert_eq!(diff.algorithm, "sha256");
            assert_eq!(diff.bits, 256);
            assert_eq!(diff.left, expected);
            assert_eq!(diff.left, diff.right);
            assert!(diff.equal);
        }
        other => panic!("expected hash body, got {other:?}"),
    }
    let changed = sha256.compare(&left, &different).unwrap();
    assert_eq!(changed.status, DiffStatus::Different);
    match &changed.root.body {
        DiffBody::Hash(diff) => {
            assert!(!diff.equal);
            assert_ne!(diff.left, diff.right);
            assert_eq!(diff.right, hex_bytes(&Sha256::digest(b"hello world")));
        }
        other => panic!("expected hash body, got {other:?}"),
    }

    let sha128 = DiffEngine::new(DiffOptions {
        hash_algorithm: Some(HashAlgorithm::Sha128),
        ..DiffOptions::default()
    });
    let short = sha128.compare(&left, &right).unwrap();
    match &short.root.body {
        DiffBody::Hash(diff) => {
            assert_eq!(diff.algorithm, "sha128");
            assert_eq!(diff.bits, 128);
            assert_eq!(diff.left.len(), 32);
            assert_eq!(diff.left, expected[..32]);
        }
        other => panic!("expected hash body, got {other:?}"),
    }

    let left_dir = dir.path().join("left-tree");
    let right_dir = dir.path().join("right-tree");
    for root in [&left_dir, &right_dir] {
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.txt"), b"alpha").unwrap();
        fs::write(root.join("sub/b.txt"), b"beta").unwrap();
        fs::write(root.join("ignored.log"), b"log").unwrap();
    }
    let tree_options = DiffOptions {
        hash_algorithm: Some(HashAlgorithm::Sha256),
        excludes: vec!["*.log".to_string()],
        ..DiffOptions::default()
    };
    let tree_engine = DiffEngine::new(tree_options);
    assert_eq!(
        tree_engine.compare(&left_dir, &right_dir).unwrap().status,
        DiffStatus::Equal
    );
    fs::write(right_dir.join("ignored.log"), b"changed log").unwrap();
    assert_eq!(
        tree_engine.compare(&left_dir, &right_dir).unwrap().status,
        DiffStatus::Equal
    );
    fs::write(right_dir.join("sub/b.txt"), b"beta changed").unwrap();
    assert_eq!(
        tree_engine.compare(&left_dir, &right_dir).unwrap().status,
        DiffStatus::Different
    );
}
