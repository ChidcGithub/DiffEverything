//! Bounded RAR4/RAR5 archive header parser.
//!
//! Only header metadata and packed-payload digests are inspected. Payloads are
//! never decompressed, external tools are never spawned, and malformed input
//! returns an error so the engine can fall back to a binary comparison.
//! See `docs/FORMAT-EVALUATIONS.md` for the external-tool decision and limits.

use crate::diff::filesystems::{filetime_to_iso, unix_to_iso};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const RAR4_SIGNATURE: &[u8] = b"Rar!\x1a\x07\x00";
const RAR5_SIGNATURE: &[u8] = b"Rar!\x1a\x07\x01\x00";
/// Self-extracting modules are searched up to this bound (RAR spec: 1 MiB).
const MAX_SFX_BYTES: usize = 1024 * 1024;
const MAX_RAR_FILES: usize = 4096;
const MAX_RAR_HEADERS: usize = 20_000;
const MAX_RAR5_HEADER_SIZE: usize = 2 * 1024 * 1024;
const MAX_RAR_NAME_BYTES: usize = 64 * 1024;
const MAX_RAR_EXTRA_FIELDS: usize = 256;
const MAX_RAR_STORED_DIGEST_BYTES: usize = 16 * 1024 * 1024;
const RAR_CONTENT_PREVIEW_BYTES: usize = 64;

pub fn parse_rar(bytes: &[u8]) -> Result<Value, String> {
    let (offset, version) =
        find_signature(bytes).ok_or_else(|| "rar: missing RAR signature".to_string())?;
    if version == 4 {
        parse_rar4(bytes, offset)
    } else {
        parse_rar5(bytes, offset)
    }
}

fn find_signature(bytes: &[u8]) -> Option<(usize, u8)> {
    let limit = bytes.len().min(MAX_SFX_BYTES);
    for offset in 0..limit {
        if bytes.get(offset) != Some(&b'R') {
            continue;
        }
        if slice_starts_with(bytes, offset, RAR5_SIGNATURE) {
            return Some((offset, 5));
        }
        if slice_starts_with(bytes, offset, RAR4_SIGNATURE) {
            return Some((offset, 4));
        }
    }
    None
}

fn slice_starts_with(bytes: &[u8], offset: usize, prefix: &[u8]) -> bool {
    offset
        .checked_add(prefix.len())
        .and_then(|end| bytes.get(offset..end))
        .is_some_and(|slice| slice == prefix)
}

fn rar_preview_text(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for &byte in bytes.iter().take(RAR_CONTENT_PREVIEW_BYTES) {
        if (0x20..=0x7e).contains(&byte) {
            text.push(char::from(byte));
        } else {
            text.push('.');
        }
    }
    text
}

struct RarContentInput<'a> {
    method: u64,
    stored: bool,
    directory: bool,
    encrypted: bool,
    split: bool,
    declared_size: u64,
    size_known: bool,
    packed_size: u64,
    data: Option<&'a [u8]>,
}

fn rar_content_info(input: RarContentInput<'_>) -> Value {
    let mut content = Map::new();
    content.insert("method".to_string(), json!(input.method));
    content.insert(
        "compression".to_string(),
        Value::String(if input.stored { "store" } else { "compressed" }.to_string()),
    );
    content.insert("stored".to_string(), Value::Bool(input.stored));
    content.insert("declared_size".to_string(), json!(input.declared_size));
    content.insert("packed_size".to_string(), json!(input.packed_size));
    content.insert("decompression_supported".to_string(), Value::Bool(false));
    content.insert("sha256".to_string(), Value::Null);
    content.insert("digested_bytes".to_string(), json!(0));
    content.insert("preview_hex".to_string(), Value::Null);
    content.insert("preview_text".to_string(), Value::Null);
    content.insert("truncated".to_string(), Value::Bool(false));
    content.insert("size_mismatch".to_string(), Value::Bool(false));
    content.insert("reason".to_string(), Value::Null);

    let (status, available) = if input.directory {
        content.insert(
            "reason".to_string(),
            Value::String("directory entry has no file payload".to_string()),
        );
        ("directory", false)
    } else if input.encrypted {
        content.insert(
            "reason".to_string(),
            Value::String("entry payload is encrypted".to_string()),
        );
        ("encrypted", false)
    } else if input.split {
        content.insert(
            "reason".to_string(),
            Value::String("split archive entry spans multiple volumes".to_string()),
        );
        ("split_volume", false)
    } else if !input.stored {
        content.insert(
            "reason".to_string(),
            Value::String(format!(
                "compression method {} is not decompressed",
                input.method
            )),
        );
        ("unsupported_compression", false)
    } else {
        match input.data {
            None => {
                content.insert(
                    "reason".to_string(),
                    Value::String("stored payload range is unavailable".to_string()),
                );
                ("unavailable", false)
            }
            Some(data) if data.len() > MAX_RAR_STORED_DIGEST_BYTES => {
                content.insert(
                    "reason".to_string(),
                    Value::String(format!(
                        "stored payload exceeds the {MAX_RAR_STORED_DIGEST_BYTES} byte content digest limit"
                    )),
                );
                ("content_limit_exceeded", false)
            }
            Some(data) => {
                let digest = hex(&Sha256::digest(data));
                let preview_len = data.len().min(RAR_CONTENT_PREVIEW_BYTES);
                let preview = data.get(..preview_len).unwrap_or(&[]);
                content.insert("sha256".to_string(), Value::String(digest));
                content.insert("digested_bytes".to_string(), json!(data.len()));
                content.insert("preview_hex".to_string(), Value::String(hex(preview)));
                content.insert(
                    "preview_text".to_string(),
                    Value::String(rar_preview_text(preview)),
                );
                content.insert(
                    "size_mismatch".to_string(),
                    Value::Bool(input.size_known && input.declared_size != data.len() as u64),
                );
                ("available", true)
            }
        }
    };
    content.insert("status".to_string(), Value::String(status.to_string()));
    content.insert("available".to_string(), Value::Bool(available));
    Value::Object(content)
}

fn rar_content_summary(files: &[Value], services: &[Value]) -> Value {
    let mut digested = 0u64;
    let mut encrypted = 0u64;
    let mut unsupported = 0u64;
    let mut split = 0u64;
    let mut directory = 0u64;
    let mut other = 0u64;
    for entry in files.iter().chain(services.iter()) {
        let status = entry
            .get("content")
            .and_then(|content| content.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("unavailable");
        match status {
            "available" => digested += 1,
            "encrypted" => encrypted += 1,
            "unsupported_compression" => unsupported += 1,
            "split_volume" => split += 1,
            "directory" => directory += 1,
            _ => other += 1,
        }
    }
    json!({
        "stored_only": true,
        "external_tools": false,
        "digested_entries": digested,
        "encrypted_entries": encrypted,
        "unsupported_compression_entries": unsupported,
        "split_entries": split,
        "directory_entries": directory,
        "other_unavailable_entries": other,
        "unavailable_entries": encrypted + unsupported + split + directory + other,
    })
}

fn rar_limitations() -> Value {
    json!([
        "RAR content SHA-256 is computed only for non-encrypted, non-split stored (method 0) entries up to the content digest limit; compressed payloads are not decompressed.",
        "No external decompression tools are invoked."
    ])
}

fn parse_rar4(bytes: &[u8], signature_offset: usize) -> Result<Value, String> {
    let mut position = signature_offset
        .checked_add(RAR4_SIGNATURE.len())
        .ok_or_else(|| "rar4: signature offset overflow".to_string())?;
    let mut main: Option<Value> = None;
    let mut files = Vec::new();
    let mut services = Vec::new();
    let mut end: Option<Value> = None;
    let mut truncated = false;
    let mut header_count = 0usize;

    while position < bytes.len() {
        if header_count >= MAX_RAR_HEADERS || files.len() >= MAX_RAR_FILES {
            truncated = true;
            break;
        }
        if bytes.len().saturating_sub(position) < 7 {
            break;
        }
        header_count += 1;
        let crc = read_u16_le(bytes, position)
            .ok_or_else(|| "rar4: truncated block header".to_string())?;
        let header_type =
            read_u8(bytes, position + 2).ok_or_else(|| "rar4: truncated block type".to_string())?;
        let flags = read_u16_le(bytes, position + 3)
            .ok_or_else(|| "rar4: truncated block flags".to_string())?;
        let head_size = usize::from(
            read_u16_le(bytes, position + 5)
                .ok_or_else(|| "rar4: truncated head size".to_string())?,
        );
        if head_size < 7 {
            return Err(format!(
                "rar4: block head size {head_size} is smaller than 7"
            ));
        }
        let header_end = position
            .checked_add(head_size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "rar4: header exceeds archive".to_string())?;
        let crc_data = bytes
            .get(position + 2..header_end)
            .ok_or_else(|| "rar4: missing header CRC data".to_string())?;
        if crc32(crc_data) as u16 != crc {
            return Err(format!("rar4: header CRC mismatch at offset {position}"));
        }
        let header_bytes = bytes
            .get(position..header_end)
            .ok_or_else(|| "rar4: missing header bytes".to_string())?;

        let next = match header_type {
            0x73 => {
                if head_size < 13 {
                    return Err(format!("rar4: main header too short ({head_size})"));
                }
                let high_pos_av = read_u16_le(header_bytes, 7).unwrap_or(0);
                let pos_av = read_u32_le(header_bytes, 9).unwrap_or(0);
                main = Some(json!({
                    "flags": flags,
                    "volume": flags & 0x0001 != 0,
                    "comment": flags & 0x0002 != 0,
                    "locked": flags & 0x0004 != 0,
                    "solid": flags & 0x0008 != 0,
                    "new_numbering": flags & 0x0010 != 0,
                    "authenticity_verification": flags & 0x0020 != 0,
                    "protected": flags & 0x0040 != 0,
                    "encrypted_headers": flags & 0x0080 != 0,
                    "first_volume": flags & 0x0100 != 0,
                    "high_pos_av": high_pos_av,
                    "pos_av": pos_av,
                }));
                header_end
            }
            0x74 | 0x7a => {
                let (metadata, data_end) = parse_rar4_file(bytes, position, header_bytes, flags)?;
                if header_type == 0x7a {
                    if services.len() < MAX_RAR_FILES {
                        services.push(metadata);
                    } else {
                        truncated = true;
                    }
                } else if files.len() < MAX_RAR_FILES {
                    files.push(metadata);
                } else {
                    truncated = true;
                }
                data_end
            }
            0x7b => {
                end = Some(json!({
                    "flags": flags,
                    "next_volume": flags & 0x0001 != 0,
                }));
                break;
            }
            0x78 | 0x77 => {
                let data_size = if head_size >= 11 {
                    u64::from(read_u32_le(header_bytes, 7).unwrap_or(0))
                } else {
                    0
                };
                checked_block_end(header_end, data_size, bytes.len(), "rar4")?
            }
            _ => {
                let data_size = if flags & 0x8000 != 0 {
                    if head_size < 11 {
                        return Err("rar4: long block header too short".to_string());
                    }
                    u64::from(read_u32_le(header_bytes, 7).unwrap_or(0))
                } else {
                    0
                };
                checked_block_end(header_end, data_size, bytes.len(), "rar4")?
            }
        };
        if next <= position {
            return Err("rar4: archive block did not advance".to_string());
        }
        position = next;
    }

    let Some(main_value) = main else {
        return Err("rar4: missing main archive header".to_string());
    };
    let content_summary = rar_content_summary(&files, &services);
    Ok(json!({
        "format": "rar",
        "version": 4,
        "archive_sha256": hex(&Sha256::digest(bytes)),
        "signature_offset": signature_offset,
        "main": main_value,
        "files": files,
        "file_count": files.len(),
        "services": services,
        "content_summary": content_summary,
        "limitations": rar_limitations(),
        "end": end,
        "truncated": truncated,
    }))
}

fn parse_rar4_file(
    bytes: &[u8],
    position: usize,
    header_bytes: &[u8],
    flags: u16,
) -> Result<(Value, usize), String> {
    let head_size = header_bytes.len();
    if head_size < 32 {
        return Err(format!("rar4: file header too short ({head_size})"));
    }
    let pack_low =
        read_u32_le(header_bytes, 7).ok_or_else(|| "rar4: missing packed size".to_string())?;
    let unp_low =
        read_u32_le(header_bytes, 11).ok_or_else(|| "rar4: missing unpacked size".to_string())?;
    let host_os = read_u8(header_bytes, 15).ok_or_else(|| "rar4: missing host OS".to_string())?;
    let file_crc =
        read_u32_le(header_bytes, 16).ok_or_else(|| "rar4: missing file CRC".to_string())?;
    let dos_time =
        read_u32_le(header_bytes, 20).ok_or_else(|| "rar4: missing file time".to_string())?;
    let unp_ver =
        read_u8(header_bytes, 24).ok_or_else(|| "rar4: missing unpack version".to_string())?;
    let method_raw =
        read_u8(header_bytes, 25).ok_or_else(|| "rar4: missing compression method".to_string())?;
    let name_size = usize::from(
        read_u16_le(header_bytes, 26).ok_or_else(|| "rar4: missing name size".to_string())?,
    );
    let attributes =
        read_u32_le(header_bytes, 28).ok_or_else(|| "rar4: missing attributes".to_string())?;

    // RAR4 stores the high 32-bit size words before the file name when
    // LHD_LARGE (0x0100) is set.
    let (pack_high, unp_high, name_start) = if flags & 0x0100 != 0 {
        let high_pack = read_u32_le(header_bytes, 32)
            .ok_or_else(|| "rar4: missing high packed size".to_string())?;
        let high_unp = read_u32_le(header_bytes, 36)
            .ok_or_else(|| "rar4: missing high unpacked size".to_string())?;
        (high_pack, high_unp, 40usize)
    } else {
        (0, 0, 32usize)
    };
    let name_end = name_start
        .checked_add(name_size)
        .filter(|end| *end <= head_size)
        .ok_or_else(|| "rar4: file name exceeds header".to_string())?;
    let name_bytes = header_bytes
        .get(name_start..name_end)
        .ok_or_else(|| "rar4: missing file name".to_string())?;
    let name = decode_name(name_bytes);
    if flags & 0x0400 != 0 && name_end.checked_add(8).is_none_or(|end| end > head_size) {
        return Err("rar4: salt field exceeds header".to_string());
    }

    let packed_size = (u64::from(pack_high) << 32) | u64::from(pack_low);
    let unpacked_size = (u64::from(unp_high) << 32) | u64::from(unp_low);
    let header_end = position
        .checked_add(head_size)
        .ok_or_else(|| "rar4: header offset overflow".to_string())?;
    let data_start = header_end;
    let packed_len = usize::try_from(packed_size)
        .map_err(|_| "rar4: packed size does not fit in address space".to_string())?;
    let data_end = data_start
        .checked_add(packed_len)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| "rar4: packed data exceeds archive".to_string())?;

    let directory = (flags & 0x00e0) == 0x00e0;
    let mut file = Map::new();
    file.insert("name".to_string(), Value::String(name));
    file.insert("host_os".to_string(), json!(host_os));
    file.insert("method".to_string(), json!(method_raw.saturating_sub(0x30)));
    file.insert("unpack_version".to_string(), json!(unp_ver));
    file.insert("flags".to_string(), json!(flags));
    file.insert("packed_size".to_string(), json!(packed_size));
    file.insert("unpacked_size".to_string(), json!(unpacked_size));
    file.insert(
        "crc32".to_string(),
        Value::String(format!("{file_crc:08x}")),
    );
    file.insert("attributes".to_string(), json!(attributes));
    file.insert("directory".to_string(), Value::Bool(directory));
    file.insert("encrypted".to_string(), Value::Bool(flags & 0x0004 != 0));
    file.insert("split_before".to_string(), Value::Bool(flags & 0x0001 != 0));
    file.insert("split_after".to_string(), Value::Bool(flags & 0x0002 != 0));
    file.insert("large".to_string(), Value::Bool(flags & 0x0100 != 0));
    if let Some(modified) = dos_time_to_iso(dos_time) {
        file.insert("mtime".to_string(), Value::String(modified));
    }
    let data = bytes.get(data_start..data_end);
    if packed_size > 0
        && let Some(data) = data
    {
        file.insert(
            "packed_sha256".to_string(),
            Value::String(hex(&Sha256::digest(data))),
        );
    }
    let encrypted = flags & 0x0004 != 0;
    let split = flags & 0x0003 != 0;
    let content = rar_content_info(RarContentInput {
        method: u64::from(method_raw.saturating_sub(0x30)),
        stored: method_raw == 0x30,
        directory,
        encrypted,
        split,
        declared_size: unpacked_size,
        size_known: true,
        packed_size,
        data,
    });
    file.insert("content".to_string(), content);
    Ok((Value::Object(file), data_end))
}

fn parse_rar5(bytes: &[u8], signature_offset: usize) -> Result<Value, String> {
    let mut position = signature_offset
        .checked_add(RAR5_SIGNATURE.len())
        .ok_or_else(|| "rar5: signature offset overflow".to_string())?;
    let mut main: Option<Value> = None;
    let mut files = Vec::new();
    let mut services = Vec::new();
    let mut end: Option<Value> = None;
    let mut truncated = false;
    let mut header_count = 0usize;

    while position < bytes.len() {
        if header_count >= MAX_RAR_HEADERS || files.len() >= MAX_RAR_FILES {
            truncated = true;
            break;
        }
        if bytes.len().saturating_sub(position) < 5 {
            return Err("rar5: truncated header prefix".to_string());
        }
        header_count += 1;
        let header_crc =
            read_u32_le(bytes, position).ok_or_else(|| "rar5: missing header CRC".to_string())?;
        let mut size_cursor = position + 4;
        let size_start = size_cursor;
        let header_size_u64 =
            read_vint(bytes, &mut size_cursor).map_err(|error| format!("rar5: {error}"))?;
        if size_cursor - size_start > 3 {
            return Err("rar5: header size vint exceeds 3 bytes".to_string());
        }
        let header_size = usize::try_from(header_size_u64)
            .map_err(|_| "rar5: header size does not fit in address space".to_string())?;
        if header_size == 0 || header_size > MAX_RAR5_HEADER_SIZE {
            return Err(format!("rar5: invalid header size {header_size}"));
        }
        let header_data_start = size_cursor;
        let header_total = (header_data_start - position)
            .checked_add(header_size)
            .ok_or_else(|| "rar5: header size overflow".to_string())?;
        let block_end = position
            .checked_add(header_total)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "rar5: header exceeds archive".to_string())?;
        let crc_data = bytes
            .get(position + 4..block_end)
            .ok_or_else(|| "rar5: missing header CRC data".to_string())?;
        if crc32(crc_data) != header_crc {
            return Err(format!("rar5: header CRC mismatch at offset {position}"));
        }
        let header = bytes
            .get(header_data_start..block_end)
            .ok_or_else(|| "rar5: missing header data".to_string())?;
        let mut cursor = 0usize;
        let header_type =
            read_vint(header, &mut cursor).map_err(|error| format!("rar5: {error}"))?;
        let flags = read_vint(header, &mut cursor).map_err(|error| format!("rar5: {error}"))?;
        let extra_size = if flags & 0x0001 != 0 {
            usize::try_from(
                read_vint(header, &mut cursor).map_err(|error| format!("rar5: {error}"))?,
            )
            .map_err(|_| "rar5: extra area size does not fit in address space".to_string())?
        } else {
            0
        };
        let data_size = if flags & 0x0002 != 0 {
            read_vint(header, &mut cursor).map_err(|error| format!("rar5: {error}"))?
        } else {
            0
        };
        let extra_start = header
            .len()
            .checked_sub(extra_size)
            .ok_or_else(|| "rar5: extra area exceeds header".to_string())?;
        if cursor > extra_start {
            return Err("rar5: common header fields exceed header size".to_string());
        }
        let fields = header
            .get(..extra_start)
            .ok_or_else(|| "rar5: missing header fields".to_string())?;
        let extra = header
            .get(extra_start..)
            .ok_or_else(|| "rar5: missing extra area".to_string())?;
        let data_start = block_end;
        let data_len = usize::try_from(data_size)
            .map_err(|_| "rar5: data size does not fit in address space".to_string())?;
        let data_end = data_start
            .checked_add(data_len)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "rar5: data area exceeds archive".to_string())?;

        match header_type {
            1 => {
                let archive_flags =
                    read_vint(fields, &mut cursor).map_err(|error| format!("rar5: {error}"))?;
                let volume_number = if archive_flags & 0x0002 != 0 {
                    Some(read_vint(fields, &mut cursor).map_err(|error| format!("rar5: {error}"))?)
                } else {
                    None
                };
                let mut main_map = Map::new();
                main_map.insert("flags".to_string(), json!(flags));
                main_map.insert("archive_flags".to_string(), json!(archive_flags));
                main_map.insert(
                    "volume".to_string(),
                    Value::Bool(archive_flags & 0x0001 != 0),
                );
                main_map.insert(
                    "solid".to_string(),
                    Value::Bool(archive_flags & 0x0004 != 0),
                );
                main_map.insert(
                    "recovery_record".to_string(),
                    Value::Bool(archive_flags & 0x0008 != 0),
                );
                main_map.insert(
                    "locked".to_string(),
                    Value::Bool(archive_flags & 0x0010 != 0),
                );
                if let Some(number) = volume_number {
                    main_map.insert("volume_number".to_string(), json!(number));
                }
                parse_main_extra(extra, &mut main_map)?;
                main = Some(Value::Object(main_map));
            }
            2 | 3 => {
                let mut file_map =
                    parse_rar5_file(fields, &mut cursor, extra, flags, data_size, header_type)?;
                let content_data = bytes.get(data_start..data_end);
                if header_type == 2
                    && data_size > 0
                    && let Some(data) = content_data
                {
                    file_map.insert(
                        "packed_sha256".to_string(),
                        Value::String(hex(&Sha256::digest(data))),
                    );
                }
                let method = file_map
                    .get("compression")
                    .and_then(|compression| compression.get("method"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let directory = file_map
                    .get("directory")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let encrypted = file_map
                    .get("encrypted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let split = file_map
                    .get("split_before")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || file_map
                        .get("split_after")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                let declared_size = file_map
                    .get("unpacked_size")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let size_unknown = file_map
                    .get("unpacked_size_unknown")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let content = rar_content_info(RarContentInput {
                    method,
                    stored: method == 0,
                    directory,
                    encrypted,
                    split,
                    declared_size,
                    size_known: !size_unknown,
                    packed_size: data_size,
                    data: content_data,
                });
                file_map.insert("content".to_string(), content);
                if header_type == 2 {
                    if files.len() < MAX_RAR_FILES {
                        files.push(Value::Object(file_map));
                    } else {
                        truncated = true;
                    }
                } else if services.len() < MAX_RAR_FILES {
                    services.push(Value::Object(file_map));
                } else {
                    truncated = true;
                }
            }
            4 => {
                return Err("rar5: encrypted headers are not parsed".to_string());
            }
            5 => {
                let end_flags =
                    read_vint(fields, &mut cursor).map_err(|error| format!("rar5: {error}"))?;
                end = Some(json!({
                    "flags": flags,
                    "end_flags": end_flags,
                    "next_volume": end_flags & 0x0001 != 0,
                }));
                break;
            }
            _ => {}
        }

        let next = data_end;
        if next <= position {
            return Err("rar5: archive block did not advance".to_string());
        }
        position = next;
    }

    let Some(main_value) = main else {
        return Err("rar5: missing main archive header".to_string());
    };
    let content_summary = rar_content_summary(&files, &services);
    Ok(json!({
        "format": "rar",
        "version": 5,
        "archive_sha256": hex(&Sha256::digest(bytes)),
        "signature_offset": signature_offset,
        "main": main_value,
        "files": files,
        "file_count": files.len(),
        "services": services,
        "content_summary": content_summary,
        "limitations": rar_limitations(),
        "end": end,
        "truncated": truncated,
    }))
}

fn parse_main_extra(extra: &[u8], main: &mut Map<String, Value>) -> Result<(), String> {
    let mut position = 0usize;
    let mut count = 0usize;
    while position < extra.len() {
        if count >= MAX_RAR_EXTRA_FIELDS {
            return Err("rar5: too many main extra records".to_string());
        }
        count += 1;
        let record_size =
            read_vint(extra, &mut position).map_err(|error| format!("rar5: {error}"))?;
        if record_size == 0 {
            break;
        }
        let record_size = usize::try_from(record_size)
            .map_err(|_| "rar5: extra record size overflow".to_string())?;
        let record_end = position
            .checked_add(record_size)
            .filter(|end| *end <= extra.len())
            .ok_or_else(|| "rar5: extra record exceeds extra area".to_string())?;
        let record = extra
            .get(..record_end)
            .ok_or_else(|| "rar5: missing extra record".to_string())?;
        let mut cursor = position;
        let record_type =
            read_vint(record, &mut cursor).map_err(|error| format!("rar5: {error}"))?;
        match record_type {
            0x01 => {
                let flags =
                    read_vint(record, &mut cursor).map_err(|error| format!("rar5: {error}"))?;
                if flags & 0x0001 != 0 {
                    let offset =
                        read_vint(record, &mut cursor).map_err(|error| format!("rar5: {error}"))?;
                    if offset != 0 {
                        main.insert("quick_open_offset".to_string(), json!(offset));
                    }
                }
                if flags & 0x0002 != 0 {
                    let offset =
                        read_vint(record, &mut cursor).map_err(|error| format!("rar5: {error}"))?;
                    if offset != 0 {
                        main.insert("recovery_offset".to_string(), json!(offset));
                    }
                }
            }
            0x02 => {
                let flags =
                    read_vint(record, &mut cursor).map_err(|error| format!("rar5: {error}"))?;
                if flags & 0x0001 != 0 {
                    let name_len =
                        read_vint(record, &mut cursor).map_err(|error| format!("rar5: {error}"))?;
                    let name_len = usize::try_from(name_len)
                        .map_err(|_| "rar5: metadata name length overflow".to_string())?;
                    if name_len > MAX_RAR_NAME_BYTES {
                        return Err("rar5: metadata name exceeds limit".to_string());
                    }
                    let name_end = cursor
                        .checked_add(name_len)
                        .filter(|end| *end <= record_end)
                        .ok_or_else(|| "rar5: truncated metadata name".to_string())?;
                    if let Some(name_bytes) = record.get(cursor..name_end) {
                        let name = decode_name(name_bytes);
                        if !name.is_empty() {
                            main.insert("archive_name".to_string(), Value::String(name));
                        }
                    }
                    cursor = name_end;
                }
                if flags & 0x0002 != 0 {
                    let unix_time = flags & 0x0004 != 0;
                    let nanos = flags & 0x0008 != 0;
                    if unix_time {
                        if nanos {
                            let value = read_u64_le(record, cursor)
                                .ok_or_else(|| "rar5: truncated metadata time".to_string())?;
                            main.insert(
                                "original_time".to_string(),
                                Value::String(unix_to_iso(
                                    i64::try_from(value / 1_000_000_000).unwrap_or(i64::MAX),
                                )),
                            );
                        } else {
                            let value = read_u32_le(record, cursor)
                                .ok_or_else(|| "rar5: truncated metadata time".to_string())?;
                            main.insert(
                                "original_time".to_string(),
                                Value::String(unix_to_iso(i64::from(value))),
                            );
                        }
                    } else {
                        let value = read_u64_le(record, cursor)
                            .ok_or_else(|| "rar5: truncated metadata time".to_string())?;
                        main.insert(
                            "original_time".to_string(),
                            Value::String(filetime_to_iso(value)),
                        );
                    }
                }
            }
            _ => {}
        }
        position = record_end;
    }
    Ok(())
}

fn parse_rar5_file(
    fields: &[u8],
    cursor: &mut usize,
    extra: &[u8],
    header_flags: u64,
    data_size: u64,
    header_type: u64,
) -> Result<Map<String, Value>, String> {
    let field_end = fields.len();
    let file_flags = read_fields_vint(fields, cursor)?;
    let unpacked_size = read_fields_vint(fields, cursor)?;
    let attributes = read_fields_vint(fields, cursor)?;
    let mtime = if file_flags & 0x0002 != 0 {
        let value =
            read_u32_le(fields, *cursor).ok_or_else(|| "rar5: truncated file mtime".to_string())?;
        *cursor = cursor
            .checked_add(4)
            .filter(|end| *end <= field_end)
            .ok_or_else(|| "rar5: file mtime exceeds header".to_string())?;
        Some(value)
    } else {
        None
    };
    let crc = if file_flags & 0x0004 != 0 {
        let value =
            read_u32_le(fields, *cursor).ok_or_else(|| "rar5: truncated file CRC".to_string())?;
        *cursor = cursor
            .checked_add(4)
            .filter(|end| *end <= field_end)
            .ok_or_else(|| "rar5: file CRC exceeds header".to_string())?;
        Some(value)
    } else {
        None
    };
    let compression_info = read_fields_vint(fields, cursor)?;
    let host_os = read_fields_vint(fields, cursor)?;
    let name_len = read_fields_vint(fields, cursor)?;
    let name_len = usize::try_from(name_len)
        .map_err(|_| "rar5: file name length does not fit in address space".to_string())?;
    if name_len > MAX_RAR_NAME_BYTES {
        return Err(format!(
            "rar5: file name exceeds {MAX_RAR_NAME_BYTES} bytes"
        ));
    }
    let name_end = cursor
        .checked_add(name_len)
        .filter(|end| *end <= field_end)
        .ok_or_else(|| "rar5: file name exceeds header".to_string())?;
    let name_bytes = fields
        .get(*cursor..name_end)
        .ok_or_else(|| "rar5: missing file name".to_string())?;
    let name = decode_name(name_bytes);
    *cursor = name_end;

    let mut file = Map::new();
    file.insert("name".to_string(), Value::String(name));
    file.insert("flags".to_string(), json!(header_flags));
    file.insert("file_flags".to_string(), json!(file_flags));
    file.insert(
        "directory".to_string(),
        Value::Bool(file_flags & 0x0001 != 0),
    );
    file.insert("packed_size".to_string(), json!(data_size));
    file.insert("unpacked_size".to_string(), json!(unpacked_size));
    file.insert(
        "unpacked_size_unknown".to_string(),
        Value::Bool(file_flags & 0x0008 != 0),
    );
    file.insert("attributes".to_string(), json!(attributes));
    file.insert("host_os".to_string(), json!(host_os));
    file.insert(
        "split_before".to_string(),
        Value::Bool(header_flags & 0x0008 != 0),
    );
    file.insert(
        "split_after".to_string(),
        Value::Bool(header_flags & 0x0010 != 0),
    );
    file.insert("service".to_string(), Value::Bool(header_type == 3));
    file.insert(
        "compression".to_string(),
        json!({
            "version": compression_info & 0x003f,
            "method": (compression_info >> 7) & 0x0007,
            "solid": compression_info & 0x0040 != 0,
        }),
    );
    if let Some(value) = mtime {
        file.insert(
            "mtime".to_string(),
            Value::String(unix_to_iso(i64::from(value))),
        );
    }
    if let Some(value) = crc {
        file.insert("crc32".to_string(), Value::String(format!("{value:08x}")));
    }

    let mut position = 0usize;
    let mut count = 0usize;
    while position < extra.len() {
        if count >= MAX_RAR_EXTRA_FIELDS {
            return Err("rar5: too many file extra records".to_string());
        }
        count += 1;
        let record_size =
            read_vint(extra, &mut position).map_err(|error| format!("rar5: {error}"))?;
        if record_size == 0 {
            break;
        }
        let record_size = usize::try_from(record_size)
            .map_err(|_| "rar5: file extra record size overflow".to_string())?;
        let record_end = position
            .checked_add(record_size)
            .filter(|end| *end <= extra.len())
            .ok_or_else(|| "rar5: file extra record exceeds extra area".to_string())?;
        let record = extra
            .get(..record_end)
            .ok_or_else(|| "rar5: missing file extra record".to_string())?;
        let mut record_cursor = position;
        let record_type =
            read_vint(record, &mut record_cursor).map_err(|error| format!("rar5: {error}"))?;
        match record_type {
            0x01 => {
                let version = read_vint(record, &mut record_cursor)
                    .map_err(|error| format!("rar5: {error}"))?;
                let encryption_flags = read_vint(record, &mut record_cursor)
                    .map_err(|error| format!("rar5: {error}"))?;
                let kdf_count = read_u8(record, record_cursor)
                    .ok_or_else(|| "rar5: truncated file encryption".to_string())?;
                record_cursor = record_cursor
                    .checked_add(1)
                    .and_then(|value| value.checked_add(32))
                    .filter(|end| *end <= record_end)
                    .ok_or_else(|| "rar5: truncated file encryption salt/IV".to_string())?;
                if encryption_flags & 0x0001 != 0
                    && record_cursor
                        .checked_add(12)
                        .is_none_or(|end| end > record_end)
                {
                    return Err("rar5: truncated file encryption check".to_string());
                }
                file.insert("encrypted".to_string(), Value::Bool(true));
                file.insert(
                    "encryption".to_string(),
                    json!({
                        "version": version,
                        "flags": encryption_flags,
                        "kdf_count": kdf_count,
                    }),
                );
            }
            0x02 => {
                let hash_type = read_vint(record, &mut record_cursor)
                    .map_err(|error| format!("rar5: {error}"))?;
                if hash_type == 0 {
                    let digest_end = record_cursor
                        .checked_add(32)
                        .filter(|end| *end <= record_end)
                        .ok_or_else(|| "rar5: truncated BLAKE2sp digest".to_string())?;
                    let digest = record
                        .get(record_cursor..digest_end)
                        .ok_or_else(|| "rar5: missing BLAKE2sp digest".to_string())?;
                    file.insert(
                        "hash".to_string(),
                        json!({
                            "type": "blake2sp",
                            "hex": hex(digest),
                        }),
                    );
                } else {
                    file.insert("hash".to_string(), json!({ "type_value": hash_type }));
                }
            }
            0x03 => {
                let flags = read_vint(record, &mut record_cursor)
                    .map_err(|error| format!("rar5: {error}"))?;
                let unix_time = flags & 0x0001 != 0;
                let mtime_present = flags & 0x0002 != 0;
                let ctime_present = flags & 0x0004 != 0;
                let atime_present = flags & 0x0008 != 0;
                let has_nanos = flags & 0x0010 != 0;
                let parse_time = |cursor: &mut usize| -> Result<String, String> {
                    if unix_time {
                        let seconds = read_u32_le(record, *cursor)
                            .ok_or_else(|| "rar5: truncated extra time".to_string())?;
                        *cursor = cursor
                            .checked_add(4)
                            .filter(|end| *end <= record_end)
                            .ok_or_else(|| "rar5: extra time exceeds record".to_string())?;
                        Ok(unix_to_iso(i64::from(seconds)))
                    } else {
                        let value = read_u64_le(record, *cursor)
                            .ok_or_else(|| "rar5: truncated extra time".to_string())?;
                        *cursor = cursor
                            .checked_add(8)
                            .filter(|end| *end <= record_end)
                            .ok_or_else(|| "rar5: extra time exceeds record".to_string())?;
                        Ok(filetime_to_iso(value))
                    }
                };
                if mtime_present {
                    let value = parse_time(&mut record_cursor)?;
                    file.insert("mtime".to_string(), Value::String(value));
                }
                if ctime_present {
                    let value = parse_time(&mut record_cursor)?;
                    file.insert("ctime".to_string(), Value::String(value));
                }
                if atime_present {
                    let value = parse_time(&mut record_cursor)?;
                    file.insert("atime".to_string(), Value::String(value));
                }
                if unix_time && has_nanos {
                    let nanos_count = [mtime_present, ctime_present, atime_present]
                        .into_iter()
                        .filter(|present| *present)
                        .count();
                    if record_cursor
                        .checked_add(nanos_count.saturating_mul(4))
                        .is_none_or(|end| end > record_end)
                    {
                        return Err("rar5: truncated time nanoseconds".to_string());
                    }
                }
            }
            0x04 => {
                let _flags = read_vint(record, &mut record_cursor)
                    .map_err(|error| format!("rar5: {error}"))?;
                let version = read_vint(record, &mut record_cursor)
                    .map_err(|error| format!("rar5: {error}"))?;
                if version != 0 {
                    file.insert("version".to_string(), json!(version));
                }
            }
            0x05 => {
                let redir_type = read_vint(record, &mut record_cursor)
                    .map_err(|error| format!("rar5: {error}"))?;
                let flags = read_vint(record, &mut record_cursor)
                    .map_err(|error| format!("rar5: {error}"))?;
                let target_len = read_vint(record, &mut record_cursor)
                    .map_err(|error| format!("rar5: {error}"))?;
                let target_len = usize::try_from(target_len)
                    .map_err(|_| "rar5: redirection target length overflow".to_string())?;
                if target_len > MAX_RAR_NAME_BYTES {
                    return Err("rar5: redirection target exceeds limit".to_string());
                }
                let target_end = record_cursor
                    .checked_add(target_len)
                    .filter(|end| *end <= record_end)
                    .ok_or_else(|| "rar5: truncated redirection target".to_string())?;
                let target = record
                    .get(record_cursor..target_end)
                    .map(decode_name)
                    .unwrap_or_default();
                file.insert(
                    "redirection".to_string(),
                    json!({
                        "type": redir_type,
                        "flags": flags,
                        "target": target,
                    }),
                );
                let _ = target_end;
            }
            0x06 => {
                let flags = read_vint(record, &mut record_cursor)
                    .map_err(|error| format!("rar5: {error}"))?;
                let mut owner = Map::new();
                if flags & 0x0001 != 0 {
                    let len = read_vint(record, &mut record_cursor)
                        .map_err(|error| format!("rar5: {error}"))?;
                    let len = usize::try_from(len)
                        .map_err(|_| "rar5: owner name length overflow".to_string())?;
                    if len > MAX_RAR_NAME_BYTES {
                        return Err("rar5: owner name exceeds limit".to_string());
                    }
                    let end = record_cursor
                        .checked_add(len)
                        .filter(|end| *end <= record_end)
                        .ok_or_else(|| "rar5: truncated owner name".to_string())?;
                    let name = record
                        .get(record_cursor..end)
                        .map(decode_name)
                        .unwrap_or_default();
                    owner.insert("user".to_string(), Value::String(name));
                    let _ = end;
                }
                if flags & 0x0002 != 0 {
                    let len = read_vint(record, &mut record_cursor)
                        .map_err(|error| format!("rar5: {error}"))?;
                    let len = usize::try_from(len)
                        .map_err(|_| "rar5: group name length overflow".to_string())?;
                    if len > MAX_RAR_NAME_BYTES {
                        return Err("rar5: group name exceeds limit".to_string());
                    }
                    let end = record_cursor
                        .checked_add(len)
                        .filter(|end| *end <= record_end)
                        .ok_or_else(|| "rar5: truncated group name".to_string())?;
                    let name = record
                        .get(record_cursor..end)
                        .map(decode_name)
                        .unwrap_or_default();
                    owner.insert("group".to_string(), Value::String(name));
                    let _ = end;
                }
                if flags & 0x0004 != 0 {
                    let uid = read_vint(record, &mut record_cursor)
                        .map_err(|error| format!("rar5: {error}"))?;
                    owner.insert("uid".to_string(), json!(uid));
                }
                if flags & 0x0008 != 0 {
                    let gid = read_vint(record, &mut record_cursor)
                        .map_err(|error| format!("rar5: {error}"))?;
                    owner.insert("gid".to_string(), json!(gid));
                }
                file.insert("unix_owner".to_string(), Value::Object(owner));
            }
            _ => {}
        }
        position = record_end;
    }
    Ok(file)
}

fn read_fields_vint(fields: &[u8], cursor: &mut usize) -> Result<u64, String> {
    if *cursor >= fields.len() {
        return Err("rar5: truncated file header field".to_string());
    }
    read_vint(fields, cursor).map_err(|error| format!("rar5: {error}"))
}

fn decode_name(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(bytes.get(..end).unwrap_or(bytes))
        .trim_end_matches('\0')
        .to_string()
}

fn checked_block_end(
    header_end: usize,
    data_size: u64,
    archive_len: usize,
    label: &str,
) -> Result<usize, String> {
    let data_len = usize::try_from(data_size)
        .map_err(|_| format!("{label}: block data size does not fit in address space"))?;
    header_end
        .checked_add(data_len)
        .filter(|end| *end <= archive_len)
        .ok_or_else(|| format!("{label}: block data exceeds archive"))
}

fn dos_time_to_iso(dos: u32) -> Option<String> {
    let date = ((dos >> 16) & 0xffff) as u16;
    let time = (dos & 0xffff) as u16;
    let year = 1980 + i64::from((date >> 9) & 0x7f);
    let month = i64::from((date >> 5) & 0x0f);
    let day = i64::from(date & 0x1f);
    let hour = (time >> 11) & 0x1f;
    let minute = (time >> 5) & 0x3f;
    let second = (time & 0x1f) * 2;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}"
    ))
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn read_u8(bytes: &[u8], offset: usize) -> Option<u8> {
    bytes.get(offset).copied()
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
}

fn read_vint(bytes: &[u8], cursor: &mut usize) -> Result<u64, String> {
    let mut value = 0u128;
    let mut shift = 0u32;
    for _ in 0..10 {
        let byte = *bytes
            .get(*cursor)
            .ok_or_else(|| "truncated vint".to_string())?;
        *cursor = (*cursor)
            .checked_add(1)
            .ok_or_else(|| "vint cursor overflow".to_string())?;
        let low = u128::from(byte & 0x7f);
        let shifted = low
            .checked_shl(shift)
            .ok_or_else(|| "vint overflow".to_string())?;
        value |= shifted;
        if value > u128::from(u64::MAX) {
            return Err("vint exceeds u64".to_string());
        }
        if byte & 0x80 == 0 {
            return u64::try_from(value).map_err(|_| "vint exceeds u64".to_string());
        }
        shift = shift
            .checked_add(7)
            .ok_or_else(|| "vint shift overflow".to_string())?;
    }
    Err("vint exceeds 10 bytes".to_string())
}

#[cfg(test)]
#[path = "../../tests/unit/diff/rar.rs"]
mod tests;
