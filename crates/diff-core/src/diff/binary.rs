use crate::model::{BinaryDiff, BinaryTail, HexRow, PresenceSide};

const BYTES_PER_ROW: usize = 16;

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
