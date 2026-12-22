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

fn scan_file(file: &mut File, length: u64) -> io::Result<FileStats> {
    file.seek(SeekFrom::Start(0))?;
    let mut buffer = vec![0u8; CHUNK_BYTES + 4];
    let mut carry = 0usize;
    let mut valid_utf8 = true;
    let mut counter = LineCounter::default();
    let mut total_read = 0u64;
    loop {
        let read = file.read(&mut buffer[carry..carry + CHUNK_BYTES])?;
        if read == 0 {
            break;
        }
        total_read += read as u64;
        let new_bytes_start = carry;
        let new_bytes_end = carry + read;
        if valid_utf8 {
            match std::str::from_utf8(&buffer[..new_bytes_end]) {
                Ok(_) => carry = 0,
                Err(error) => {
                    if error.error_len().is_some() {
                        valid_utf8 = false;
                    } else {
                        let valid = error.valid_up_to();
                        let remaining = new_bytes_end - valid;
                        if remaining > 3 {
                            valid_utf8 = false;
                        } else {
                            buffer.copy_within(valid..new_bytes_end, 0);
                            carry = remaining;
                        }
                    }
                }
            }
        }
        counter.feed(&buffer[new_bytes_start..new_bytes_end]);
        if total_read > length {
            break;
        }
    }
    if carry != 0 {
        valid_utf8 = false;
    }
    if total_read != length {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "text file changed while scanning",
        ));
    }
    let final_newline = length == 0 || matches!(counter.last_byte, Some(b'\n' | b'\r'));
    Ok(FileStats {
        lines: counter.lines(),
        final_newline,
        valid_utf8,
    })
}

fn count_lines_range(file: &mut File, start: u64, length: u64) -> io::Result<usize> {
    file.seek(SeekFrom::Start(start))?;
    let mut buffer = vec![0u8; CHUNK_BYTES];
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

fn common_prefix_files(left: &mut File, right: &mut File, max: u64) -> io::Result<u64> {
    left.seek(SeekFrom::Start(0))?;
    right.seek(SeekFrom::Start(0))?;
    let mut left_buffer = vec![0u8; CHUNK_BYTES];
    let mut right_buffer = vec![0u8; CHUNK_BYTES];
    let mut offset = 0u64;
    while offset < max {
        let want = (max - offset).min(CHUNK_BYTES as u64) as usize;
        left.read_exact(&mut left_buffer[..want])?;
        right.read_exact(&mut right_buffer[..want])?;
        if left_buffer[..want] != right_buffer[..want] {
            let mismatch = left_buffer[..want]
                .iter()
                .zip(&right_buffer[..want])
                .position(|(a, b)| a != b)
                .unwrap_or(want);
            return Ok(offset + mismatch as u64);
        }
        offset += want as u64;
    }
    Ok(max)
}

fn common_suffix_files(
    left: &mut File,
    right: &mut File,
    left_length: u64,
    right_length: u64,
    prefix: u64,
) -> io::Result<u64> {
    let max = (left_length - prefix).min(right_length - prefix);
    let mut matched = 0u64;
    let mut left_buffer = vec![0u8; CHUNK_BYTES];
    let mut right_buffer = vec![0u8; CHUNK_BYTES];
    while matched < max {
        let want = (max - matched).min(CHUNK_BYTES as u64) as usize;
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

fn line_start_before_file(file: &mut File, index: u64, length: u64) -> io::Result<u64> {
    let mut end = index.min(length);
    let mut buffer = vec![0u8; 64 * 1024];
    while end > 0 {
        let start = end.saturating_sub(buffer.len() as u64);
        let want = (end - start) as usize;
        read_exact_at(file, start, &mut buffer[..want])?;
        if let Some(position) = memchr::memrchr2(b'\r', b'\n', &buffer[..want]) {
            return Ok(start + position as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

fn previous_line_start_file(file: &mut File, end: u64, length: u64) -> io::Result<u64> {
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
    line_start_before_file(file, content_end, length)
}

fn find_next_eol_in_range(file: &mut File, start: u64, end: u64) -> io::Result<Option<u64>> {
    if start >= end {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(start))?;
    let mut buffer = vec![0u8; CHUNK_BYTES];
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
) -> io::Result<u64> {
    for _ in 0..lines {
        if position >= length {
            return Ok(length);
        }
        let Some(terminator) = find_next_eol_in_range(file, position, length)? else {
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

fn byte_difference_ratio_files(
    left: &mut File,
    right: &mut File,
    left_length: u64,
    right_length: u64,
    prefix: u64,
) -> io::Result<f64> {
    if left_length == 0 && right_length == 0 {
        return Ok(0.0);
    }
    if left_length == 0 || right_length == 0 {
        return Ok(1.0);
    }
    let common = left_length.min(right_length);
    let start = prefix.min(common);
    let mut changed = left_length.abs_diff(right_length);
    let mut offset = start;
    let mut left_buffer = vec![0u8; CHUNK_BYTES];
    let mut right_buffer = vec![0u8; CHUNK_BYTES];
    while offset < common {
        let want = (common - offset).min(CHUNK_BYTES as u64) as usize;
        read_exact_at(left, offset, &mut left_buffer[..want])?;
        read_exact_at(right, offset, &mut right_buffer[..want])?;
        let a = &left_buffer[..want];
        let b = &right_buffer[..want];
        let chunks = want / 8;
        for index in 0..chunks {
            let base = index * 8;
            let a_word = u64::from_ne_bytes(a[base..base + 8].try_into().unwrap());
            let b_word = u64::from_ne_bytes(b[base..base + 8].try_into().unwrap());
            let xor = a_word ^ b_word;
            if xor != 0 {
                changed += xor.to_ne_bytes().iter().filter(|byte| **byte != 0).count() as u64;
            }
        }
        for index in chunks * 8..want {
            if a[index] != b[index] {
                changed += 1;
            }
        }
        offset += want as u64;
    }
    let changed = changed as f64;
    let left_len = left_length as f64;
    let right_len = right_length as f64;
    Ok(((changed / left_len + changed / right_len) / 2.0).clamp(0.0, 1.0))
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
    let left_stats = scan_file(left, left_length)?;
    let right_stats = scan_file(right, right_length)?;
    if !left_stats.valid_utf8 || !right_stats.valid_utf8 {
        return Ok(None);
    }

    let prefix = common_prefix_files(left, right, left_length.min(right_length))?;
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
        line_start_before_file(left, prefix.saturating_sub(1), left_length)?
    };
    let prefix_lines = count_lines_range(left, 0, prefix_end)?;

    let suffix = common_suffix_files(left, right, left_length, right_length, prefix)?;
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
            let Some(terminator) = find_next_eol_in_range(left, remaining_start, remaining_end)?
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
    let suffix_lines = count_lines_range(
        left,
        left_suffix_line_start,
        left_length - left_suffix_line_start,
    )?;

    let middle_start_line = prefix_lines.saturating_sub(context);
    let middle_start = if prefix_lines <= context {
        0
    } else {
        let mut start = prefix_end;
        for _ in 0..context {
            start = previous_line_start_file(left, start, left_length)?;
        }
        start
    };
    let middle_end_for = |file: &mut File, suffix_start: u64, length: u64| -> io::Result<u64> {
        if suffix_lines <= context {
            return Ok(length);
        }
        advance_lines_file(file, suffix_start, context, length)
    };
    let left_middle_end = middle_end_for(left, left_suffix_line_start, left_length)?;
    let right_middle_end = middle_end_for(right, right_suffix_line_start, right_length)?;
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
        byte_difference_ratio_files(left, right, left_length, right_length, prefix)?;

    Ok(Some(TextWindow {
        left_middle,
        right_middle,
        middle_start_line,
        left_lines: left_stats.lines,
        right_lines: right_stats.lines,
        left_final_newline: left_stats.final_newline,
        right_final_newline: right_stats.final_newline,
        byte_difference_ratio,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::text;

    #[test]
    fn window_matches_full_text_diff_across_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let left_path = dir.path().join("left.txt");
        let right_path = dir.path().join("right.txt");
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
        std::fs::write(&left_path, &left).unwrap();
        std::fs::write(&right_path, &right).unwrap();
        let window = try_text_window(
            &left_path,
            &right_path,
            left.len() as u64,
            right.len() as u64,
            3,
        )
        .unwrap()
        .expect("valid UTF-8 text window");

        let full = text::compare_text_options(&left, &right, 3, 1_000, false, false);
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
