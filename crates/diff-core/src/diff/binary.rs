use crate::model::{BinaryDiff, BinaryTail, HexRow, PresenceSide};
use std::fs::File;
use std::io::{BufReader, ErrorKind, Read};
use std::path::Path;

const BYTES_PER_ROW: usize = 16;
const STREAM_BUFFER_BYTES: usize = 64 * 1024;

/// File-backed equivalent of [`compare_binary`] used by lazy mode.
///
/// The files are read in sixteen-byte rows through two fixed 64 KiB buffers,
/// so peak extra memory is independent of file size. Returns `Ok(None)` when
/// the files no longer match the caller's metadata snapshot (a concurrent
/// resize), letting the engine fall back to its bounded full-read path.
pub fn compare_binary_files(
    left_path: &Path,
    right_path: &Path,
    left_len: u64,
    right_len: u64,
    max_rows: usize,
) -> std::io::Result<Option<BinaryDiff>> {
    let left_file = File::open(left_path)?;
    let right_file = File::open(right_path)?;
    if left_file.metadata()?.len() != left_len || right_file.metadata()?.len() != right_len {
        return Ok(None);
    }
    let mut left = BufReader::with_capacity(STREAM_BUFFER_BYTES, left_file);
    let mut right = BufReader::with_capacity(STREAM_BUFFER_BYTES, right_file);
    let max_len = left_len.max(right_len);
    let common = left_len.min(right_len);
    let mut offset = 0u64;
    let mut differing_bytes = 0u64;
    let mut first_difference = None;
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut common_equal = true;
    let mut extra_byte: Option<u8> = None;
    let mut extra_same = true;

    while offset < max_len {
        let row_len = (max_len - offset).min(BYTES_PER_ROW as u64) as usize;
        let left_n = left_len.saturating_sub(offset).min(row_len as u64) as usize;
        let right_n = right_len.saturating_sub(offset).min(row_len as u64) as usize;
        let mut left_buffer = [0u8; BYTES_PER_ROW];
        let mut right_buffer = [0u8; BYTES_PER_ROW];
        if left_n > 0
            && let Err(error) = left.read_exact(&mut left_buffer[..left_n])
        {
            return if error.kind() == ErrorKind::UnexpectedEof {
                Ok(None)
            } else {
                Err(error)
            };
        }
        if right_n > 0
            && let Err(error) = right.read_exact(&mut right_buffer[..right_n])
        {
            return if error.kind() == ErrorKind::UnexpectedEof {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let mut row_differs = false;
        for index in 0..row_len {
            let left_byte = (index < left_n).then_some(left_buffer[index]);
            let right_byte = (index < right_n).then_some(right_buffer[index]);
            let absolute = offset + index as u64;
            if absolute < common {
                if left_byte != right_byte {
                    common_equal = false;
                }
            } else {
                let extra = if left_n > right_n {
                    left_byte
                } else {
                    right_byte
                };
                if let Some(byte) = extra {
                    match extra_byte {
                        Some(first) if first != byte => extra_same = false,
                        None => extra_byte = Some(byte),
                        _ => {}
                    }
                }
            }
            if left_byte != right_byte {
                differing_bytes += 1;
                if first_difference.is_none() {
                    first_difference = Some(absolute);
                }
                row_differs = true;
            }
        }
        if row_differs {
            if rows.len() < max_rows {
                rows.push(HexRow {
                    offset,
                    left_hex: format_hex(&left_buffer[..left_n], row_len),
                    right_hex: format_hex(&right_buffer[..right_n], row_len),
                    left_ascii: format_ascii(&left_buffer[..left_n], row_len),
                    right_ascii: format_ascii(&right_buffer[..right_n], row_len),
                });
            } else {
                truncated = true;
            }
        }
        offset += row_len as u64;
    }

    if left.get_ref().metadata()?.len() != left_len
        || right.get_ref().metadata()?.len() != right_len
    {
        return Ok(None);
    }

    if left_len != right_len && common_equal {
        let (side, extra_len) = if left_len > right_len {
            (PresenceSide::LeftOnly, left_len - right_len)
        } else {
            (PresenceSide::RightOnly, right_len - left_len)
        };
        return Ok(Some(BinaryDiff {
            left_len,
            right_len,
            differing_bytes: extra_len,
            first_difference: Some(common),
            rows: Vec::new(),
            tail: Some(BinaryTail {
                side,
                start: common,
                length: extra_len,
                repeated_byte: if extra_same { extra_byte } else { None },
            }),
            truncated: false,
        }));
    }

    Ok(Some(BinaryDiff {
        left_len,
        right_len,
        differing_bytes,
        first_difference,
        rows,
        tail: None,
        truncated,
    }))
}

/// Produce a human-readable hex diff. Only rows with differences are kept;
/// the scan still counts every differing byte so the summary is exact.
pub fn compare_binary(left: &[u8], right: &[u8], max_rows: usize) -> BinaryDiff {
    let max_len = left.len().max(right.len());
    let mut start_offset = 0usize;
    if left.len() != right.len() {
        let common = left.len().min(right.len());
        if left[..common] == right[..common] {
            let (side, extra) = if left.len() > right.len() {
                (PresenceSide::LeftOnly, &left[common..])
            } else {
                (PresenceSide::RightOnly, &right[common..])
            };
            let repeated_byte = extra
                .first()
                .copied()
                .filter(|byte| extra.iter().all(|candidate| candidate == byte));
            return BinaryDiff {
                left_len: left.len() as u64,
                right_len: right.len() as u64,
                differing_bytes: extra.len() as u64,
                first_difference: Some(common as u64),
                rows: Vec::new(),
                tail: Some(BinaryTail {
                    side,
                    start: common as u64,
                    length: extra.len() as u64,
                    repeated_byte,
                }),
                truncated: false,
            };
        }
        // The overlapping prefix differs. Locate its first differing row so
        // the main loop does not rescan equal rows before it.
        let mut offset = 0usize;
        while offset < common {
            let end = (offset + BYTES_PER_ROW).min(common);
            if left[offset..end] != right[offset..end] {
                start_offset = offset;
                break;
            }
            offset = end;
        }
    }

    let mut differing_bytes = 0u64;
    let mut first_difference = None;
    let mut rows = Vec::new();
    let mut truncated = false;

    let mut offset = start_offset;
    while offset < max_len {
        let end = (offset + BYTES_PER_ROW).min(max_len);
        let row_len = end - offset;
        let left_row = left.get(offset..end.min(left.len())).unwrap_or_default();
        let right_row = right.get(offset..end.min(right.len())).unwrap_or_default();

        if left_row != right_row {
            for index in 0..row_len {
                let left_byte = left.get(offset + index);
                let right_byte = right.get(offset + index);
                if left_byte != right_byte {
                    differing_bytes += 1;
                    if first_difference.is_none() {
                        first_difference = Some((offset + index) as u64);
                    }
                }
            }

            if rows.len() < max_rows {
                rows.push(HexRow {
                    offset: offset as u64,
                    left_hex: format_hex(left_row, row_len),
                    right_hex: format_hex(right_row, row_len),
                    left_ascii: format_ascii(left_row, row_len),
                    right_ascii: format_ascii(right_row, row_len),
                });
            } else {
                truncated = true;
            }
        }

        offset = end;
    }

    BinaryDiff {
        left_len: left.len() as u64,
        right_len: right.len() as u64,
        differing_bytes,
        first_difference,
        rows,
        tail: None,
        truncated,
    }
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

fn format_hex(bytes: &[u8], len: usize) -> String {
    let mut out = String::with_capacity(len * 3);
    for index in 0..len {
        if index > 0 {
            out.push(' ');
        }
        match bytes.get(index) {
            Some(byte) => {
                let byte = *byte;
                out.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
                out.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
            }
            None => out.push_str("--"),
        }
    }
    out
}

fn format_ascii(bytes: &[u8], len: usize) -> String {
    let mut out = String::with_capacity(len);
    for index in 0..len {
        match bytes.get(index) {
            Some(byte) if byte.is_ascii_graphic() || *byte == b' ' => out.push(char::from(*byte)),
            Some(_) => out.push('.'),
            None => out.push(' '),
        }
    }
    out
}

#[cfg(test)]
#[path = "../../tests/unit/diff/binary.rs"]
mod tests;
