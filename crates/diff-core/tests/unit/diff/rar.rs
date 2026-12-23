//! Unit tests for the bounded RAR4/RAR5 header parser.

use super::*;
use crate::diff::filesystems::unix_to_iso;

fn crc32_test(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

fn push_vint(buffer: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        buffer.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    buffer.push(value as u8);
}

fn rar4_header(header_type: u8, flags: u16, body: &[u8]) -> Vec<u8> {
    let head_size = u16::try_from(7 + body.len()).unwrap();
    let mut header = vec![0u8; 7];
    header[2] = header_type;
    header[3..5].copy_from_slice(&flags.to_le_bytes());
    header[5..7].copy_from_slice(&head_size.to_le_bytes());
    header.extend_from_slice(body);
    let crc = crc32_test(&header[2..]) as u16;
    header[0..2].copy_from_slice(&crc.to_le_bytes());
    header
}

fn build_rar4_method(
    name: &str,
    data: &[u8],
    unpacked_size: u32,
    flags: u16,
    method_raw: u8,
) -> Vec<u8> {
    let mut archive = Vec::new();
    archive.extend_from_slice(RAR4_SIGNATURE);
    archive.extend_from_slice(&rar4_header(0x73, 0, &[0u8; 6]));
    let mut body = vec![0u8; 25];
    body[0..4].copy_from_slice(&(data.len() as u32).to_le_bytes());
    body[4..8].copy_from_slice(&unpacked_size.to_le_bytes());
    body[8] = 3; // Unix host
    body[9..13].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    let dos_date = (((2024 - 1980) as u32) << 9) | (1 << 5) | 2;
    let dos_time = (3u32 << 11) | (4 << 5) | (6 / 2);
    body[13..17].copy_from_slice(&((dos_date << 16) | dos_time).to_le_bytes());
    body[17] = 29;
    body[18] = method_raw;
    body[19..21].copy_from_slice(&(name.len() as u16).to_le_bytes());
    body[21..25].copy_from_slice(&0x20u32.to_le_bytes());
    let mut header_body = body;
    if flags & 0x0100 != 0 {
        header_body.extend_from_slice(&0u32.to_le_bytes());
        header_body.extend_from_slice(&0u32.to_le_bytes());
    }
    header_body.extend_from_slice(name.as_bytes());
    archive.extend_from_slice(&rar4_header(0x74, flags, &header_body));
    archive.extend_from_slice(data);
    archive.extend_from_slice(&rar4_header(0x7b, 0, &[]));
    archive
}

fn build_rar4(name: &str, data: &[u8], unpacked_size: u32, flags: u16) -> Vec<u8> {
    build_rar4_method(name, data, unpacked_size, flags, 0x30)
}

fn rar5_block(header_data: &[u8]) -> Vec<u8> {
    let mut size_bytes = Vec::new();
    push_vint(&mut size_bytes, header_data.len() as u64);
    let mut crc_input = size_bytes.clone();
    crc_input.extend_from_slice(header_data);
    let crc = crc32_test(&crc_input);
    let mut block = Vec::new();
    block.extend_from_slice(&crc.to_le_bytes());
    block.extend_from_slice(&size_bytes);
    block.extend_from_slice(header_data);
    block
}

#[allow(clippy::too_many_arguments)]
fn build_rar5_full(
    name: &str,
    data: &[u8],
    unpacked_size: u64,
    mtime: u32,
    crc: u32,
    compression_info: u64,
    encrypted: bool,
    split_before: bool,
) -> Vec<u8> {
    let mut archive = Vec::new();
    archive.extend_from_slice(RAR5_SIGNATURE);

    let mut main_data = Vec::new();
    push_vint(&mut main_data, 1); // main header
    push_vint(&mut main_data, 0); // header flags
    push_vint(&mut main_data, 0); // archive flags
    archive.extend_from_slice(&rar5_block(&main_data));

    let hash = [0xabu8; 32];
    let mut extra_record = Vec::new();
    if encrypted {
        push_vint(&mut extra_record, 36); // type + version + flags + kdf count + salt/IV
        push_vint(&mut extra_record, 0x01); // file encryption record
        push_vint(&mut extra_record, 0);
        push_vint(&mut extra_record, 0);
        extra_record.push(1); // KDF count
        extra_record.extend_from_slice(&[0u8; 32]);
    }
    push_vint(&mut extra_record, 34); // record size: type + hash type + digest
    push_vint(&mut extra_record, 0x02); // file hash record
    push_vint(&mut extra_record, 0x00); // BLAKE2sp
    extra_record.extend_from_slice(&hash);

    let header_flags: u64 = 0x0003 | if split_before { 0x0008 } else { 0 };
    let mut file_data = Vec::new();
    push_vint(&mut file_data, 2); // file header
    push_vint(&mut file_data, header_flags); // extra area + data area
    push_vint(&mut file_data, extra_record.len() as u64);
    push_vint(&mut file_data, data.len() as u64);
    let file_flags = 0x0002 | 0x0004; // UTIME + CRC32
    push_vint(&mut file_data, file_flags);
    push_vint(&mut file_data, unpacked_size);
    push_vint(&mut file_data, 0x20);
    file_data.extend_from_slice(&mtime.to_le_bytes());
    file_data.extend_from_slice(&crc.to_le_bytes());
    push_vint(&mut file_data, compression_info);
    push_vint(&mut file_data, 1); // Unix host OS
    push_vint(&mut file_data, name.len() as u64);
    file_data.extend_from_slice(name.as_bytes());
    file_data.extend_from_slice(&extra_record);

    archive.extend_from_slice(&rar5_block(&file_data));
    archive.extend_from_slice(data);

    let mut end_data = Vec::new();
    push_vint(&mut end_data, 5);
    push_vint(&mut end_data, 0);
    push_vint(&mut end_data, 0);
    archive.extend_from_slice(&rar5_block(&end_data));
    archive
}

fn build_rar5(name: &str, data: &[u8], unpacked_size: u64, mtime: u32, crc: u32) -> Vec<u8> {
    build_rar5_full(name, data, unpacked_size, mtime, crc, 0, false, false)
}

#[test]
fn parses_rar4_headers_and_payload_digest() {
    let archive = build_rar4("hello.txt", b"hello", 11, 0);
    let value = parse_rar(&archive).unwrap();
    assert_eq!(value["format"], "rar");
    assert_eq!(value["version"], 4);
    assert_eq!(value["file_count"], 1);
    assert_eq!(value["files"][0]["name"], "hello.txt");
    assert_eq!(value["files"][0]["packed_size"], 5);
    assert_eq!(value["files"][0]["unpacked_size"], 11);
    assert_eq!(value["files"][0]["crc32"], "12345678");
    assert_eq!(value["files"][0]["mtime"], "2024-01-02T03:04:06");
    assert_eq!(value["files"][0]["method"], 0);
    assert_eq!(value["files"][0]["directory"], false);
    assert!(value["files"][0]["packed_sha256"].is_string());
    assert_eq!(value["end"]["next_volume"], false);
}

#[test]
fn parses_rar4_large_sizes_and_services() {
    let mut archive = Vec::new();
    archive.extend_from_slice(RAR4_SIGNATURE);
    archive.extend_from_slice(&rar4_header(0x73, 0x0001, &[0u8; 6]));
    let service_body = {
        let mut body = vec![0u8; 25];
        body[0..4].copy_from_slice(&3u32.to_le_bytes());
        body[4..8].copy_from_slice(&3u32.to_le_bytes());
        body[19..21].copy_from_slice(&0u16.to_le_bytes());
        body
    };
    archive.extend_from_slice(&rar4_header(0x7a, 0, &service_body));
    archive.extend_from_slice(b"abc");
    let mut body = vec![0u8; 25];
    body[0..4].copy_from_slice(&1u32.to_le_bytes());
    body[4..8].copy_from_slice(&1u32.to_le_bytes());
    body[19..21].copy_from_slice(&1u16.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes()); // high packed low word
    body.extend_from_slice(&1u32.to_le_bytes()); // high unpacked low word
    body.extend_from_slice(b"x");
    archive.extend_from_slice(&rar4_header(0x74, 0x0100, &body));
    archive.extend_from_slice(b"q");
    let value = parse_rar(&archive).unwrap();
    assert_eq!(value["main"]["volume"], true);
    assert_eq!(value["services"][0]["name"], "");
    assert_eq!(value["files"][0]["name"], "x");
    assert_eq!(value["files"][0]["packed_size"], 1);
    assert_eq!(value["files"][0]["unpacked_size"], (1u64 << 32) | 1);
}

#[test]
fn parses_rar5_headers_hash_and_extra_fields() {
    let archive = build_rar5(
        "docs/report.bin",
        b"packed",
        4096,
        1_700_000_000,
        0xdeadbeef,
    );
    let value = parse_rar(&archive).unwrap();
    assert_eq!(value["format"], "rar");
    assert_eq!(value["version"], 5);
    assert_eq!(value["file_count"], 1);
    let file = &value["files"][0];
    assert_eq!(file["name"], "docs/report.bin");
    assert_eq!(file["packed_size"], 6);
    assert_eq!(file["unpacked_size"], 4096);
    assert_eq!(file["crc32"], "deadbeef");
    assert_eq!(file["mtime"], unix_to_iso(1_700_000_000));
    assert_eq!(file["hash"]["type"], "blake2sp");
    assert_eq!(file["hash"]["hex"], "ab".repeat(32));
    assert_eq!(file["compression"]["method"], 0);
    assert!(file["packed_sha256"].is_string());
    assert_eq!(value["services"].as_array().map(Vec::len), Some(0));
}

#[test]
fn rar_detects_metadata_changes_through_structured_diff() {
    let old = build_rar5("a.bin", b"one", 10, 1_700_000_000, 1);
    let new = build_rar5("b.bin", b"two", 12, 1_700_000_001, 2);
    let old_value = parse_rar(&old).unwrap();
    let new_value = parse_rar(&new).unwrap();
    let diff = crate::diff::structured::compare_values("rar", &old_value, &new_value, 100);
    assert!(!diff.changes.is_empty());
    assert!(
        diff.changes
            .iter()
            .any(|change| change.path == "$.files[0].name")
    );
    assert!(
        diff.changes
            .iter()
            .any(|change| change.path == "$.files[0].unpacked_size")
    );
    let equal_diff = crate::diff::structured::compare_values("rar", &old_value, &old_value, 100);
    assert!(equal_diff.changes.is_empty());
}

#[test]
fn rar4_payload_changes_change_packed_digest() {
    let old = build_rar4("a.txt", b"data", 4, 0);
    let new = build_rar4("a.txt", b"DATA", 4, 0);
    let old_value = parse_rar(&old).unwrap();
    let new_value = parse_rar(&new).unwrap();
    assert_ne!(
        old_value["files"][0]["packed_sha256"],
        new_value["files"][0]["packed_sha256"]
    );
}

#[test]
fn malformed_rar_headers_return_errors() {
    assert!(parse_rar(b"not a rar archive").is_err());
    assert!(parse_rar(RAR4_SIGNATURE).is_err());
    assert!(parse_rar(RAR5_SIGNATURE).is_err());

    let mut bad_crc = build_rar4("a.txt", b"x", 1, 0);
    bad_crc[2] ^= 0xff;
    assert!(parse_rar(&bad_crc).is_err());

    let mut truncated = build_rar4("a.txt", b"x", 1, 0);
    truncated.truncate(RAR4_SIGNATURE.len() + 9);
    assert!(parse_rar(&truncated).is_err());

    let mut bad_rar5 = build_rar5("a.txt", b"x", 1, 1, 1);
    bad_rar5[RAR5_SIGNATURE.len()] ^= 0xff;
    assert!(parse_rar(&bad_rar5).is_err());
}

#[test]
fn rar5_header_size_vint_must_stay_bounded() {
    let mut archive = Vec::new();
    archive.extend_from_slice(RAR5_SIGNATURE);
    archive.extend_from_slice(&[0u8; 4]);
    archive.extend_from_slice(&[0x81, 0x80, 0x80, 0x00]);
    assert!(parse_rar(&archive).is_err());
}

#[test]
fn rar4_stored_content_digest_and_unsupported_markers() {
    let archive = build_rar4("hello.txt", b"hello", 5, 0);
    let value = parse_rar(&archive).unwrap();
    let content = &value["files"][0]["content"];
    assert_eq!(content["status"], "available");
    assert_eq!(content["available"], true);
    assert_eq!(content["stored"], true);
    assert_eq!(content["compression"], "store");
    assert_eq!(content["digested_bytes"], 5);
    assert_eq!(content["sha256"], hex(&Sha256::digest(b"hello")));
    assert_eq!(content["preview_text"], "hello");
    assert_eq!(content["size_mismatch"], false);
    assert_eq!(
        value["files"][0]["packed_sha256"],
        value["files"][0]["content"]["sha256"]
    );
    assert_eq!(value["content_summary"]["digested_entries"], 1);
    assert_eq!(value["content_summary"]["stored_only"], true);
    assert_eq!(value["content_summary"]["external_tools"], false);
    assert!(!value["limitations"].as_array().unwrap().is_empty());

    let compressed = build_rar4_method("packed.txt", b"x", 1, 0, 0x31);
    let value = parse_rar(&compressed).unwrap();
    assert_eq!(
        value["files"][0]["content"]["status"],
        "unsupported_compression"
    );
    assert_eq!(value["files"][0]["content"]["available"], false);
    assert!(value["files"][0]["content"]["sha256"].is_null());
    assert!(
        value["files"][0]["content"]["reason"]
            .as_str()
            .unwrap()
            .contains("not decompressed")
    );
    assert_eq!(
        value["content_summary"]["unsupported_compression_entries"],
        1
    );
    assert!(value["files"][0]["packed_sha256"].is_string());

    let encrypted = build_rar4("enc.txt", b"secret", 6, 0x0004);
    let value = parse_rar(&encrypted).unwrap();
    assert_eq!(value["files"][0]["content"]["status"], "encrypted");
    assert_eq!(value["files"][0]["content"]["available"], false);
    assert!(value["files"][0]["content"]["sha256"].is_null());
    assert_eq!(value["content_summary"]["encrypted_entries"], 1);

    let split = build_rar4("part.txt", b"part", 4, 0x0001);
    let value = parse_rar(&split).unwrap();
    assert_eq!(value["files"][0]["content"]["status"], "split_volume");
    assert_eq!(value["content_summary"]["split_entries"], 1);

    let directory = build_rar4("dir", b"", 0, 0x00e0);
    let value = parse_rar(&directory).unwrap();
    assert_eq!(value["files"][0]["content"]["status"], "directory");
    assert_eq!(value["content_summary"]["directory_entries"], 1);
}

#[test]
fn rar5_stored_content_digest_and_unsupported_markers() {
    let archive = build_rar5("hello.txt", b"hello", 5, 1_700_000_000, 0);
    let value = parse_rar(&archive).unwrap();
    let content = &value["files"][0]["content"];
    assert_eq!(content["status"], "available");
    assert_eq!(content["available"], true);
    assert_eq!(content["stored"], true);
    assert_eq!(content["method"], 0);
    assert_eq!(content["digested_bytes"], 5);
    assert_eq!(content["sha256"], hex(&Sha256::digest(b"hello")));
    assert_eq!(content["preview_text"], "hello");
    assert_eq!(content["size_mismatch"], false);
    assert_eq!(
        value["files"][0]["packed_sha256"],
        value["files"][0]["content"]["sha256"]
    );
    assert_eq!(value["content_summary"]["digested_entries"], 1);

    // The legacy fixture declared a mismatched unpacked size for stored data.
    let legacy = build_rar5("legacy.bin", b"packed", 4096, 1, 1);
    let value = parse_rar(&legacy).unwrap();
    assert_eq!(value["files"][0]["content"]["status"], "available");
    assert_eq!(value["files"][0]["content"]["size_mismatch"], true);

    let compressed = build_rar5_full("a.txt", b"x", 1, 1, 1, 1 << 7, false, false);
    let value = parse_rar(&compressed).unwrap();
    assert_eq!(value["files"][0]["compression"]["method"], 1);
    assert_eq!(
        value["files"][0]["content"]["status"],
        "unsupported_compression"
    );
    assert_eq!(value["files"][0]["content"]["available"], false);
    assert_eq!(
        value["content_summary"]["unsupported_compression_entries"],
        1
    );

    let encrypted = build_rar5_full("e.txt", b"secret", 6, 1, 1, 0, true, false);
    let value = parse_rar(&encrypted).unwrap();
    assert_eq!(value["files"][0]["encrypted"], true);
    assert_eq!(value["files"][0]["content"]["status"], "encrypted");
    assert_eq!(value["files"][0]["content"]["available"], false);
    assert!(value["files"][0]["content"]["sha256"].is_null());
    assert_eq!(value["content_summary"]["encrypted_entries"], 1);

    let split = build_rar5_full("s.txt", b"part", 4, 1, 1, 0, false, true);
    let value = parse_rar(&split).unwrap();
    assert_eq!(value["files"][0]["split_before"], true);
    assert_eq!(value["files"][0]["content"]["status"], "split_volume");
    assert_eq!(value["content_summary"]["split_entries"], 1);
}
