//! Bounded-memory comparison window for large UTF-8 text files.
//!
//! Instead of holding both complete files in memory, this module scans them in
//! fixed-size chunks to validate UTF-8, count lines, find the common byte
//! prefix/suffix, and compute the same byte-difference ratio as the in-memory
//! fast path. Only the changed middle (plus context) is materialized for the
//! line diff.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const CHUNK_BYTES: usize = 256 * 1024;
const MAX_MIDDLE_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) struct TextWindow {
    pub left_middle: String,
    pub right_middle: String,
    pub middle_start_line: usize,
    pub left_lines: usize,
    pub right_lines: usize,
    pub left_final_newline: bool,
    pub right_final_newline: bool,
    pub byte_difference_ratio: f64,
}

struct FileStats {
    lines: usize,
    final_newline: bool,
    valid_utf8: bool,
    contains_nul: bool,
    has_utf8_bom: bool,
}

#[derive(Default)]
struct LineCounter {
    count: usize,
    pending_cr: bool,
    has_trailing: bool,
    last_byte: Option<u8>,
}

impl LineCounter {
    fn feed(&mut self, bytes: &[u8]) {
        let mut index = 0usize;
        while index < bytes.len() {
            if self.pending_cr {
                self.pending_cr = false;
                if bytes[index] == b'\n' {
                    self.last_byte = Some(b'\n');
                    index += 1;
                    continue;
                }
            }
            let Some(offset) = memchr::memchr2(b'\r', b'\n', &bytes[index..]) else {
                self.has_trailing = true;
                self.last_byte = bytes.last().copied();
                break;
            };
            if offset > 0 {
                self.has_trailing = true;
            }
            let position = index + offset;
            let byte = bytes[position];
            self.count += 1;
            self.has_trailing = false;
            self.pending_cr = byte == b'\r';
            self.last_byte = Some(byte);
            index = position + 1;
        }
    }

    fn lines(&self) -> usize {
        self.count + usize::from(self.has_trailing)
    }
}

fn read_exact_at(file: &mut File, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buffer)
}

fn byte_at(file: &mut File, position: u64, length: u64) -> io::Result<Option<u8>> {
    if position >= length {
        return Ok(None);
    }
    let mut byte = [0u8; 1];
    read_exact_at(file, position, &mut byte)?;
    Ok(Some(byte[0]))
}

struct Utf8State {
    valid: bool,
    carry: usize,
}

impl Utf8State {
    fn new() -> Self {
        Self {
            valid: true,
            carry: 0,
        }
    }

    fn process(&mut self, buffer: &mut [u8], new_end: usize) {
        if !self.valid {
            self.carry = 0;
            return;
        }
        match std::str::from_utf8(&buffer[..new_end]) {
            Ok(_) => self.carry = 0,
            Err(error) => {
                if error.error_len().is_some() {
                    self.valid = false;
                    self.carry = 0;
                } else {
                    let valid = error.valid_up_to();
                    let remaining = new_end - valid;
                    if remaining > 3 {
                        self.valid = false;
                        self.carry = 0;
                    } else {
                        buffer.copy_within(valid..new_end, 0);
                        self.carry = remaining;
                    }
                }
            }
        }
    }
}

struct PairScan {
    left: FileStats,
    right: FileStats,
    prefix: u64,
    changed_bytes: u64,
}

fn differing_bytes(left: &[u8], right: &[u8]) -> u64 {
    let mut changed = 0u64;
    let (left_chunks, left_tail) = left.as_chunks::<8>();
    let (right_chunks, right_tail) = right.as_chunks::<8>();
    for (a, b) in left_chunks.iter().zip(right_chunks.iter()) {
        let a_word = u64::from_ne_bytes(*a);
        let b_word = u64::from_ne_bytes(*b);
        let xor = a_word ^ b_word;
        if xor != 0 {
            changed += xor.to_ne_bytes().iter().filter(|byte| **byte != 0).count() as u64;
        }
    }
    for (a, b) in left_tail.iter().zip(right_tail.iter()) {
        if a != b {
            changed += 1;
        }
    }
    changed
}

/// Scan both files once from start to end: validate UTF-8, count lines,
/// compute the common prefix and count differing aligned bytes for the ratio.
fn scan_pair(
    left: &mut File,
    right: &mut File,
    left_length: u64,
    right_length: u64,
    left_buffer: &mut [u8],
    right_buffer: &mut [u8],
) -> io::Result<PairScan> {
    left.seek(SeekFrom::Start(0))?;
    right.seek(SeekFrom::Start(0))?;
    let common_length = left_length.min(right_length);
    let max_length = left_length.max(right_length);
    let mut left_utf8 = Utf8State::new();
    let mut right_utf8 = Utf8State::new();
    let mut left_counter = LineCounter::default();
    let mut right_counter = LineCounter::default();
    let mut offset = 0u64;
    let mut prefix = 0u64;
    let mut prefix_done = false;
    let mut changed_bytes = left_length.abs_diff(right_length);
    let mut left_contains_nul = false;
    let mut right_contains_nul = false;
    let mut left_has_utf8_bom = false;
    let mut right_has_utf8_bom = false;

    while offset < max_length {
        let left_start = left_utf8.carry;
        let right_start = right_utf8.carry;
        let want_left = (left_length.saturating_sub(offset)).min(CHUNK_BYTES as u64) as usize;
        let want_right = (right_length.saturating_sub(offset)).min(CHUNK_BYTES as u64) as usize;
        if want_left > 0 {
            left.read_exact(&mut left_buffer[left_start..left_start + want_left])?;
        }
        if want_right > 0 {
            right.read_exact(&mut right_buffer[right_start..right_start + want_right])?;
        }
        let left_end = left_start + want_left;
        let right_end = right_start + want_right;
        let left_new = &left_buffer[left_start..left_end];
        let right_new = &right_buffer[right_start..right_end];
        let compare_len = want_left.min(want_right);
        if compare_len > 0 {
            let left_part = &left_new[..compare_len];
            let right_part = &right_new[..compare_len];
            if !prefix_done {
                if left_part == right_part {
                    prefix += compare_len as u64;
                } else {
                    let mismatch = left_part
                        .iter()
                        .zip(right_part)
                        .position(|(a, b)| a != b)
                        .unwrap_or(compare_len);
                    prefix += mismatch as u64;
                    prefix_done = true;
                }
            }
            if offset < common_length {
                let common_part = (common_length - offset).min(compare_len as u64) as usize;
                changed_bytes +=
                    differing_bytes(&left_part[..common_part], &right_part[..common_part]);
            }
        }
        // Feed line counters before UTF-8 validation may move carry bytes.
        left_counter.feed(left_new);
        right_counter.feed(right_new);
        left_contains_nul |= memchr::memchr(0, left_new).is_some();
        right_contains_nul |= memchr::memchr(0, right_new).is_some();
        if offset == 0 {
            left_has_utf8_bom = left_new.starts_with(&[0xEF, 0xBB, 0xBF]);
            right_has_utf8_bom = right_new.starts_with(&[0xEF, 0xBB, 0xBF]);
        }
        left_utf8.process(left_buffer, left_end);
        right_utf8.process(right_buffer, right_end);
        offset += CHUNK_BYTES as u64;
    }
    if left_utf8.carry != 0 {
        left_utf8.valid = false;
    }
    if right_utf8.carry != 0 {
        right_utf8.valid = false;
    }
    if !prefix_done {
        prefix = common_length;
    }
    let left_final_newline =
        left_length == 0 || matches!(left_counter.last_byte, Some(b'\n' | b'\r'));
    let right_final_newline =
        right_length == 0 || matches!(right_counter.last_byte, Some(b'\n' | b'\r'));
    Ok(PairScan {
        left: FileStats {
            lines: left_counter.lines(),
            final_newline: left_final_newline,
            valid_utf8: left_utf8.valid,
            contains_nul: left_contains_nul,
            has_utf8_bom: left_has_utf8_bom,
        },
        right: FileStats {
            lines: right_counter.lines(),
            final_newline: right_final_newline,
            valid_utf8: right_utf8.valid,
            contains_nul: right_contains_nul,
            has_utf8_bom: right_has_utf8_bom,
        },
        prefix,
        changed_bytes,
    })
}

fn count_lines_range(
    file: &mut File,
    start: u64,
    length: u64,
    buffer: &mut [u8],
) -> io::Result<usize> {
    file.seek(SeekFrom::Start(start))?;
    let mut remaining = length;
    let mut counter = LineCounter::default();
    while remaining > 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..want])?;
        counter.feed(&buffer[..want]);
        remaining -= want as u64;
    }
    Ok(counter.lines())
}

fn prefix_and_suffix_line_counts_file(
    file: &mut File,
    prefix_end: u64,
    suffix_start: u64,
    length: u64,
    total_lines: usize,
    buffer: &mut [u8],
) -> io::Result<(usize, usize)> {
    let prefix_end = prefix_end.min(length);
    let suffix_start = suffix_start.max(prefix_end).min(length);
    let lengths = [prefix_end, suffix_start - prefix_end, length - suffix_start];
    let starts = [0u64, prefix_end, suffix_start];
    let mut order = [0usize, 1, 2];
    order.sort_unstable_by_key(|&index| lengths[index]);
    let mut counts = [0usize; 3];
    for &index in &order[..2] {
        counts[index] = count_lines_range(file, starts[index], lengths[index], buffer)?;
    }
    let counted = counts[0] + counts[1] + counts[2];
    debug_assert!(counted <= total_lines);
    counts[order[2]] = total_lines.saturating_sub(counted);
    Ok((counts[0], counts[2]))
}

fn common_suffix_files(
    left: &mut File,
    right: &mut File,
    left_length: u64,
    right_length: u64,
    prefix: u64,
    left_buffer: &mut [u8],
    right_buffer: &mut [u8],
) -> io::Result<u64> {
    let max = (left_length - prefix).min(right_length - prefix);
    let mut matched = 0u64;
    let chunk = left_buffer.len().min(right_buffer.len());
    while matched < max {
        let want = (max - matched).min(chunk as u64) as usize;
        let start = matched + want as u64;
        read_exact_at(left, left_length - start, &mut left_buffer[..want])?;
        read_exact_at(right, right_length - start, &mut right_buffer[..want])?;
        if left_buffer[..want] != right_buffer[..want] {
            let mut matching = 0usize;
            while matching < want
                && left_buffer[want - 1 - matching] == right_buffer[want - 1 - matching]
            {
                matching += 1;
            }
            return Ok(matched + matching as u64);
        }
        matched += want as u64;
    }
    Ok(matched)
}

fn is_line_boundary_file(file: &mut File, position: u64, length: u64) -> io::Result<bool> {
    if position == 0 || position >= length {
        return Ok(true);
    }
    let Some(previous) = byte_at(file, position - 1, length)? else {
        return Ok(true);
    };
    match previous {
        b'\n' => Ok(true),
        b'\r' => Ok(byte_at(file, position, length)?.is_none_or(|byte| byte != b'\n')),
        _ => Ok(false),
    }
}

fn is_line_start_file(file: &mut File, position: u64, length: u64) -> io::Result<bool> {
    if position == 0 {
        return Ok(true);
    }
    if position >= length {
        return Ok(false);
    }
    is_line_boundary_file(file, position, length)
}

fn line_start_before_file(
    file: &mut File,
    index: u64,
    length: u64,
    buffer: &mut [u8],
) -> io::Result<u64> {
    let mut end = index.min(length);
    let window = buffer.len().min(64 * 1024);
    while end > 0 {
        let start = end.saturating_sub(window as u64);
        let want = (end - start) as usize;
        read_exact_at(file, start, &mut buffer[..want])?;
        if let Some(position) = memchr::memrchr2(b'\r', b'\n', &buffer[..want]) {
            return Ok(start + position as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

fn previous_line_start_file(
    file: &mut File,
    end: u64,
    length: u64,
    buffer: &mut [u8],
) -> io::Result<u64> {
    if end == 0 {
        return Ok(0);
    }
    let mut content_end = end;
    match byte_at(file, end - 1, length)? {
        Some(b'\n') => {
            content_end -= 1;
            if content_end > 0 && byte_at(file, content_end - 1, length)? == Some(b'\r') {
                content_end -= 1;
            }
        }
        Some(b'\r') => content_end -= 1,
        _ => {}
    }
    line_start_before_file(file, content_end, length, buffer)
}

fn find_next_eol_in_range(
    file: &mut File,
    start: u64,
    end: u64,
    buffer: &mut [u8],
) -> io::Result<Option<u64>> {
    if start >= end {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(start))?;
    let mut position = start;
    while position < end {
        let want = (end - position).min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..want])?;
        if let Some(offset) = memchr::memchr2(b'\r', b'\n', &buffer[..want]) {
            return Ok(Some(position + offset as u64));
        }
        position += want as u64;
    }
    Ok(None)
}

fn advance_lines_file(
    file: &mut File,
    mut position: u64,
    lines: usize,
    length: u64,
    buffer: &mut [u8],
) -> io::Result<u64> {
    for _ in 0..lines {
        if position >= length {
            return Ok(length);
        }
        let Some(terminator) = find_next_eol_in_range(file, position, length, buffer)? else {
            return Ok(length);
        };
        let byte = byte_at(file, terminator, length)?.unwrap_or(b'\n');
        let step = if byte == b'\r'
            && terminator + 1 < length
            && byte_at(file, terminator + 1, length)? == Some(b'\n')
        {
            2
        } else {
            1
        };
        position = terminator + step;
    }
    Ok(position)
}

fn byte_difference_ratio(changed_bytes: u64, left_length: u64, right_length: u64) -> f64 {
    if left_length == 0 && right_length == 0 {
        return 0.0;
    }
    if left_length == 0 || right_length == 0 {
        return 1.0;
    }
    let changed = changed_bytes as f64;
    let left_len = left_length as f64;
    let right_len = right_length as f64;
    ((changed / left_len + changed / right_len) / 2.0).clamp(0.0, 1.0)
}

fn read_range_string(file: &mut File, start: u64, length: u64) -> io::Result<String> {
    let mut bytes = Vec::with_capacity(length as usize);
    file.seek(SeekFrom::Start(start))?;
    (&mut *file).take(length).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != length {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "text file changed while reading window",
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 window"))
}

pub(crate) fn try_text_window(
    left_path: &Path,
    right_path: &Path,
    left_length: u64,
    right_length: u64,
    context: usize,
) -> io::Result<Option<TextWindow>> {
    let mut left = File::open(left_path)?;
    let mut right = File::open(right_path)?;
    if left.metadata()?.len() != left_length || right.metadata()?.len() != right_length {
        return Ok(None);
    }
    match try_text_window_inner(&mut left, &mut right, left_length, right_length, context) {
        Ok(window) => Ok(window),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(None),
        Err(error) => Err(error),
    }
}

fn try_text_window_inner(
    left: &mut File,
    right: &mut File,
    left_length: u64,
    right_length: u64,
    context: usize,
) -> io::Result<Option<TextWindow>> {
    let mut left_buffer = vec![0u8; CHUNK_BYTES + 4];
    let mut right_buffer = vec![0u8; CHUNK_BYTES + 4];
    let scan = scan_pair(
        left,
        right,
        left_length,
        right_length,
        &mut left_buffer,
        &mut right_buffer,
    )?;
    // Fall back to the full decoding path for BOM-prefixed or NUL-containing
    // input: UTF-16 (including BOM-less files) is not plain UTF-8 even when
    // its bytes happen to form valid UTF-8, and the full path preserves the
    // decoder's encoding labels and lossiness warnings.
    if !scan.left.valid_utf8
        || !scan.right.valid_utf8
        || scan.left.contains_nul
        || scan.right.contains_nul
        || scan.left.has_utf8_bom
        || scan.right.has_utf8_bom
    {
        return Ok(None);
    }

    let prefix = scan.prefix;
    if prefix == left_length && prefix == right_length {
        // Let the normal byte-equality shortcut produce the single equal-file
        // report (and avoid scanning identical files twice).
        return Ok(None);
    }
    let prefix_end = if prefix == 0 {
        0
    } else if is_line_boundary_file(left, prefix, left_length)?
        && is_line_boundary_file(right, prefix, right_length)?
    {
        prefix
    } else {
        line_start_before_file(
            left,
            prefix.saturating_sub(1),
            left_length,
            &mut left_buffer[..CHUNK_BYTES],
        )?
    };
    let suffix = common_suffix_files(
        left,
        right,
        left_length,
        right_length,
        prefix,
        &mut left_buffer[..CHUNK_BYTES],
        &mut right_buffer[..CHUNK_BYTES],
    )?;
    let left_suffix_byte_start = left_length - suffix;
    let right_suffix_byte_start = right_length - suffix;
    let mut suffix_offset = 0u64;
    if suffix > 0 {
        loop {
            let left_position = left_suffix_byte_start + suffix_offset;
            let right_position = right_suffix_byte_start + suffix_offset;
            if is_line_start_file(left, left_position, left_length)?
                && is_line_start_file(right, right_position, right_length)?
            {
                break;
            }
            if suffix_offset >= suffix {
                break;
            }
            let remaining_start = left_suffix_byte_start + suffix_offset;
            let remaining_end = left_suffix_byte_start + suffix;
            let Some(terminator) = find_next_eol_in_range(
                left,
                remaining_start,
                remaining_end,
                &mut left_buffer[..CHUNK_BYTES],
            )?
            else {
                suffix_offset = suffix;
                break;
            };
            let byte = byte_at(left, terminator, left_length)?.unwrap_or(b'\n');
            let absolute = suffix_offset + (terminator - remaining_start);
            let step = if byte == b'\r'
                && absolute + 1 < suffix
                && byte_at(left, terminator + 1, left_length)? == Some(b'\n')
            {
                2
            } else {
                1
            };
            suffix_offset = absolute + step;
        }
    }
    let left_suffix_line_start = left_suffix_byte_start + suffix_offset;
    let right_suffix_line_start = right_suffix_byte_start + suffix_offset;
    let (prefix_lines, suffix_lines) = prefix_and_suffix_line_counts_file(
        left,
        prefix_end,
        left_suffix_line_start,
        left_length,
        scan.left.lines,
        &mut left_buffer[..CHUNK_BYTES],
    )?;

    let middle_start_line = prefix_lines.saturating_sub(context);
    let middle_start = if prefix_lines <= context {
        0
    } else {
        let mut start = prefix_end;
        for _ in 0..context {
            start = previous_line_start_file(
                left,
                start,
                left_length,
                &mut left_buffer[..CHUNK_BYTES],
            )?;
        }
        start
    };
    let left_middle_end = if suffix_lines <= context {
        left_length
    } else {
        advance_lines_file(
            left,
            left_suffix_line_start,
            context,
            left_length,
            &mut left_buffer[..CHUNK_BYTES],
        )?
    };
    let right_middle_end = if suffix_lines <= context {
        right_length
    } else {
        advance_lines_file(
            right,
            right_suffix_line_start,
            context,
            right_length,
            &mut right_buffer[..CHUNK_BYTES],
        )?
    };
    if left_middle_end < middle_start || right_middle_end < middle_start {
        return Ok(None);
    }
    let left_middle_length = left_middle_end - middle_start;
    let right_middle_length = right_middle_end - middle_start;
    if left_middle_length > MAX_MIDDLE_BYTES || right_middle_length > MAX_MIDDLE_BYTES {
        return Ok(None);
    }

    let left_middle = read_range_string(left, middle_start, left_middle_length)?;
    let right_middle = read_range_string(right, middle_start, right_middle_length)?;
    let byte_difference_ratio =
        byte_difference_ratio(scan.changed_bytes, left_length, right_length);

    Ok(Some(TextWindow {
        left_middle,
        right_middle,
        middle_start_line,
        left_lines: scan.left.lines,
        right_lines: scan.right.lines,
        left_final_newline: scan.left.final_newline,
        right_final_newline: scan.right.final_newline,
        byte_difference_ratio,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::text;

    fn assert_window_matches_full(left: &str, right: &str) {
        let dir = tempfile::tempdir().unwrap();
        let left_path = dir.path().join("left.txt");
        let right_path = dir.path().join("right.txt");
        std::fs::write(&left_path, left).unwrap();
        std::fs::write(&right_path, right).unwrap();
        let window = try_text_window(
            &left_path,
            &right_path,
            left.len() as u64,
            right.len() as u64,
            3,
        )
        .unwrap()
        .expect("valid UTF-8 text window");
        let full = text::compare_text_options(left, right, 3, 1_000, false, false);
        let mut windowed = text::compare_text_options(
            &window.left_middle,
            &window.right_middle,
            3,
            1_000,
            false,
            false,
        );
        windowed.left_lines = window.left_lines;
        windowed.right_lines = window.right_lines;
        windowed.left_final_newline = window.left_final_newline;
        windowed.right_final_newline = window.right_final_newline;
        windowed.byte_difference_ratio = window.byte_difference_ratio;
        for hunk in &mut windowed.hunks {
            hunk.old_start += window.middle_start_line;
            hunk.new_start += window.middle_start_line;
            for line in &mut hunk.lines {
                if let Some(number) = line.old_lineno.as_mut() {
                    *number += window.middle_start_line;
                }
                if let Some(number) = line.new_lineno.as_mut() {
                    *number += window.middle_start_line;
                }
            }
        }
        assert_eq!(
            serde_json::to_value(&windowed).unwrap(),
            serde_json::to_value(&full).unwrap()
        );
    }

    #[test]
    fn window_matches_full_text_diff_across_chunks() {
        let mut left = "x".repeat(CHUNK_BYTES - 1);
        left.push('é');
        left.push_str("\r\n");
        let mut right = left.clone();
        for index in 0..8_000 {
            if index == 4_000 {
                left.push_str("record-middle old\r\n");
                right.push_str("record-middle new\r\n");
            } else {
                let line = format!("record-{index:05} payload=0123456789abcdef\r\n");
                left.push_str(&line);
                right.push_str(&line);
            }
        }
        assert_window_matches_full(&left, &right);
    }

    #[test]
    fn window_matches_full_diff_for_unequal_files() {
        let mut left = "x".repeat(CHUNK_BYTES - 1);
        left.push('é');
        left.push_str("\r\n");
        let mut right = left.clone();
        for index in 0..8_000 {
            let line = format!("record-{index:05} payload=0123456789abcdef\r\n");
            let changed = if index == 900 {
                "record-00900 payload=changed-line\r\n".to_string()
            } else {
                line.clone()
            };
            left.push_str(&changed);
            if index == 1_500 {
                right.push_str("inserted-line-at-boundary\r\n");
            }
            if index != 6_000 {
                right.push_str(&changed);
            }
        }
        assert_window_matches_full(&left, &right);
    }

    #[test]
    fn invalid_utf8_falls_back_to_full_path() {
        let dir = tempfile::tempdir().unwrap();
        let left_path = dir.path().join("left.txt");
        let right_path = dir.path().join("right.txt");
        let left = b"valid line\n\xFFinvalid\n".to_vec();
        let right = b"valid line\nchanged\n".to_vec();
        std::fs::write(&left_path, &left).unwrap();
        std::fs::write(&right_path, &right).unwrap();
        assert!(
            try_text_window(
                &left_path,
                &right_path,
                left.len() as u64,
                right.len() as u64,
                3
            )
            .unwrap()
            .is_none()
        );
    }
}
