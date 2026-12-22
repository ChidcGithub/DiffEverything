//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::io::Write;

fn lzma_compress(data: &[u8]) -> Vec<u8> {
    let mut input = data;
    let mut output = Vec::new();
    lzma_rs::lzma_compress(&mut input, &mut output).unwrap();
    output
}

fn lzma_compress_known_size(data: &[u8]) -> Vec<u8> {
    let mut input = data;
    let mut output = Vec::new();
    let options = lzma_rs::compress::Options {
        unpacked_size: lzma_rs::compress::UnpackedSize::WriteToHeader(Some(data.len() as u64)),
    };
    lzma_rs::lzma_compress_with_options(&mut input, &mut output, &options).unwrap();
    output
}

fn snappy_compress(data: &[u8]) -> Vec<u8> {
    let mut encoder = snap::write::FrameEncoder::new(Vec::new());
    encoder.write_all(data).unwrap();
    encoder.into_inner().unwrap()
}

#[test]
fn lzma_roundtrips_unknown_and_known_size_streams() {
    let data = b"the quick brown fox jumps over the lazy dog\n".repeat(200);
    let compressed = lzma_compress(&data);
    assert!(compressed.len() > LZMA_HEADER_BYTES);
    assert_eq!(
        u64::from_le_bytes(compressed[5..13].try_into().unwrap()),
        u64::MAX
    );
    assert_eq!(
        decompress_lzma(&compressed, data.len() as u64).unwrap(),
        data
    );
    assert_eq!(decompress_lzma(&compressed, u64::MAX / 2).unwrap(), data);
    assert_eq!(decompress_lzma(&compressed, u64::MAX).unwrap(), data);

    let known = lzma_compress_known_size(&data);
    assert_eq!(
        u64::from_le_bytes(known[5..13].try_into().unwrap()),
        data.len() as u64
    );
    assert_eq!(decompress_lzma(&known, data.len() as u64).unwrap(), data);

    let empty = lzma_compress(b"");
    assert_eq!(decompress_lzma(&empty, 0).unwrap(), Vec::<u8>::new());
}

#[test]
fn lzma_rejects_limits_and_malformed_input() {
    let data = b"abcd".repeat(1000);
    let compressed = lzma_compress(&data);
    assert!(decompress_lzma(&compressed, data.len() as u64 - 1).is_err());
    assert!(decompress_lzma(&compressed, 0).is_err());

    let known = lzma_compress_known_size(&data);
    assert!(decompress_lzma(&known, data.len() as u64 - 1).is_err());

    assert!(decompress_lzma(&[], 100).is_err());
    assert!(decompress_lzma(&compressed[..5], 100).is_err());
    assert!(decompress_lzma(&compressed[..12], 100).is_err());

    let mut bad_properties = compressed.clone();
    bad_properties[0] = 225;
    assert!(decompress_lzma(&bad_properties, 100_000).is_err());

    let mut truncated = compressed.clone();
    truncated.truncate(truncated.len() / 2);
    assert!(decompress_lzma(&truncated, 100_000).is_err());

    assert!(decompress_lzma(&[0u8; 13], 100).is_err());
}

#[test]
fn snappy_framed_roundtrips_and_respects_limits() {
    let mut data = Vec::new();
    for index in 0..20_000u32 {
        data.extend_from_slice(&index.to_le_bytes());
    }
    let compressed = snappy_compress(&data);
    assert!(compressed.starts_with(SNAPPY_STREAM_MAGIC));

    assert_eq!(
        decompress_snappy_framed(&compressed, data.len() as u64).unwrap(),
        data
    );
    assert_eq!(
        decompress_snappy_framed(&compressed, u64::MAX / 2).unwrap(),
        data
    );
    assert_eq!(
        decompress_snappy_framed(&compressed, u64::MAX).unwrap(),
        data
    );
    assert!(decompress_snappy_framed(&compressed, data.len() as u64 - 1).is_err());
    assert!(decompress_snappy_framed(&compressed, 0).is_err());

    let magic_only = b"\xff\x06\x00\x00sNaPpY";
    assert_eq!(
        decompress_snappy_framed(magic_only, 0).unwrap(),
        Vec::<u8>::new()
    );
}

#[test]
fn snappy_framed_rejects_malformed_and_truncated_input() {
    assert!(decompress_snappy_framed(&[], 100).is_err());
    assert!(decompress_snappy_framed(b"not snappy", 100).is_err());
    assert!(decompress_snappy_framed(b"\xff\x06\x00\x00sNaPp", 100).is_err());

    let data = b"hello snappy framed world".repeat(100);
    let compressed = snappy_compress(&data);

    let mut wrong_magic = compressed.clone();
    wrong_magic[0] = 0xfe;
    assert!(decompress_snappy_framed(&wrong_magic, 100_000).is_err());

    let mut truncated = compressed.clone();
    truncated.pop();
    assert!(decompress_snappy_framed(&truncated, 100_000).is_err());

    let mut corrupted = compressed.clone();
    let last = corrupted.len() - 1;
    corrupted[last] ^= 0xff;
    assert!(decompress_snappy_framed(&corrupted, 100_000).is_err());

    let mut reserved_type = compressed.clone();
    reserved_type[10] = 0x02;
    assert!(decompress_snappy_framed(&reserved_type, 100_000).is_err());

    let mut trailing = compressed;
    trailing.extend_from_slice(&[1, 2, 3]);
    assert!(decompress_snappy_framed(&trailing, 100_000).is_err());
}

#[test]
fn budgeted_lzma_and_snappy_charge_before_materializing() {
    let data = b"budgeted output ".repeat(2_000);
    let lzma = lzma_compress(&data);
    let budget = ResourceBudget::new(128);
    let error = decompress_lzma_with_budget(&lzma, data.len() as u64, &budget).unwrap_err();
    assert!(error.contains("expanded-bytes budget exhausted"), "{error}");
    assert!(budget.expanded_bytes() <= 128);

    let snappy = snappy_compress(&data);
    let budget = ResourceBudget::new(128);
    let error =
        decompress_snappy_framed_with_budget(&snappy, data.len() as u64, &budget).unwrap_err();
    assert!(error.contains("expanded-bytes budget exhausted"), "{error}");
    assert!(budget.expanded_bytes() <= 128);

    let budget = ResourceBudget::new(data.len() as u64);
    assert_eq!(
        decompress_lzma_with_budget(&lzma, data.len() as u64, &budget).unwrap(),
        data
    );
    assert_eq!(budget.expanded_bytes(), data.len() as u64);
    let budget = ResourceBudget::new(data.len() as u64);
    assert_eq!(
        decompress_snappy_framed_with_budget(&snappy, data.len() as u64, &budget).unwrap(),
        data
    );
    assert_eq!(budget.expanded_bytes(), data.len() as u64);
}
