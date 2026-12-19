use crate::model::{InlineSpan, LineEnding, TextDiff, TextHunk, TextLine, TextTag};
use similar::{Algorithm, ChangeTag, TextDiff as SimilarDiff};

/// Split text into lines the same way `similar`'s line tokenizer does:
/// `\r\n`, `\n`, and bare `\r` all terminate a line, and terminators stay
/// attached to the line they end.
fn split_lines_inclusive(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut line_start = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' => {
                if index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
                    lines.push(&text[line_start..index + 2]);
                    index += 2;
                } else {
                    lines.push(&text[line_start..=index]);
                    index += 1;
                }
                line_start = index;
            }
            b'\n' => {
                lines.push(&text[line_start..=index]);
                index += 1;
                line_start = index;
            }
            _ => index += 1,
        }
    }
    if line_start < text.len() {
        lines.push(&text[line_start..]);
    }
    lines
}

/// Strip exactly one line terminator, keeping any literal `\r` that belongs to
/// the line body before its terminator.
fn split_line_ending(line: &str) -> (&str, LineEnding) {
    if let Some(body) = line.strip_suffix("\r\n") {
        (body, LineEnding::Crlf)
    } else if let Some(body) = line.strip_suffix('\n') {
        (body, LineEnding::Lf)
    } else if let Some(body) = line.strip_suffix('\r') {
        (body, LineEnding::Cr)
    } else {
        (line, LineEnding::NoNewline)
    }
}

/// Compare two decoded strings line-by-line, keeping a few lines of context
/// around every changed region.
fn byte_difference_ratio(left: &str, right: &str) -> f64 {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let left_len = left.len() as f64;
    let right_len = right.len() as f64;
    if left.is_empty() && right.is_empty() {
        return 0.0;
    }
    if left.is_empty() || right.is_empty() {
        return 1.0;
    }
    let common = left.len().min(right.len());
    let mut changed = left.len().abs_diff(right.len()) as f64;
    for index in 0..common {
        if left[index] != right[index] {
            changed += 1.0;
        }
    }
    ((changed / left_len + changed / right_len) / 2.0).clamp(0.0, 1.0)
}

pub fn compare_text(left: &str, right: &str, context: usize, max_hunks: usize) -> TextDiff {
    compare_text_impl(left, right, left, right, context, max_hunks)
}

/// Compare with whitespace/case normalization. The normalized text is used
/// only for matching lines; the report still displays the original lines.
pub fn compare_text_options(
    left: &str,
    right: &str,
    context: usize,
    max_hunks: usize,
    ignore_whitespace: bool,
    ignore_case: bool,
) -> TextDiff {
    if !ignore_whitespace && !ignore_case {
        return compare_text(left, right, context, max_hunks);
    }
    let normalized_left = normalize_for_compare(left, ignore_whitespace, ignore_case);
    let normalized_right = normalize_for_compare(right, ignore_whitespace, ignore_case);
    compare_text_impl(
        &normalized_left,
        &normalized_right,
        left,
        right,
        context,
        max_hunks,
    )
}

fn normalize_for_compare(text: &str, ignore_whitespace: bool, ignore_case: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for line in split_lines_inclusive(text) {
        let (body, ending) = split_line_ending(line);
        let mut body = if ignore_case {
            body.to_lowercase()
        } else {
            body.to_string()
        };
        if ignore_whitespace {
            body = body.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        out.push_str(&body);
        // Line-ending style is normalized, but a missing final newline is a
        // real difference and must stay visible to the line diff.
        if ending != LineEnding::NoNewline {
            out.push('\n');
        }
    }
    out
}

fn compare_text_impl(
    diff_left: &str,
    diff_right: &str,
    original_left: &str,
    original_right: &str,
    context: usize,
    max_hunks: usize,
) -> TextDiff {
    let original_left_lines = split_lines_inclusive(original_left);
    let original_right_lines = split_lines_inclusive(original_right);

    // Most large files differ only near the beginning or end. Strip the
    // common line prefix/suffix before running Myers/patience, so the diff
    // works on the small changed middle instead of the whole file. Without
    // normalization the two inputs are the same allocation, so reuse the
    // already split original lines instead of allocating a second copy.
    let left_diff_owned;
    let left_diff_lines: &[&str] = if std::ptr::eq(diff_left, original_left) {
        &original_left_lines
    } else {
        left_diff_owned = split_lines_inclusive(diff_left);
        &left_diff_owned
    };
    let right_diff_owned;
    let right_diff_lines: &[&str] = if std::ptr::eq(diff_right, original_right) {
        &original_right_lines
    } else {
        right_diff_owned = split_lines_inclusive(diff_right);
        &right_diff_owned
    };
    let mut common_prefix = 0usize;
    while common_prefix < left_diff_lines.len()
        && common_prefix < right_diff_lines.len()
        && left_diff_lines[common_prefix] == right_diff_lines[common_prefix]
    {
        common_prefix += 1;
    }
    let mut common_suffix = 0usize;
    while common_suffix < left_diff_lines.len().saturating_sub(common_prefix)
        && common_suffix < right_diff_lines.len().saturating_sub(common_prefix)
        && left_diff_lines[left_diff_lines.len() - 1 - common_suffix]
            == right_diff_lines[right_diff_lines.len() - 1 - common_suffix]
    {
        common_suffix += 1;
    }
    let middle_start = common_prefix.saturating_sub(context);
    // `context` comes from the command line and may be arbitrarily large. Use
    // saturating arithmetic here: a plain `+` overflows for values close to
    // `usize::MAX`, which in release builds can wrap to a tiny range and make
    // two different files look equal.
    let left_end = left_diff_lines
        .len()
        .saturating_sub(common_suffix)
        .saturating_add(context)
        .min(left_diff_lines.len());
    let right_end = right_diff_lines
        .len()
        .saturating_sub(common_suffix)
        .saturating_add(context)
        .min(right_diff_lines.len());
    let left_middle = left_diff_lines[middle_start..left_end].concat();
    let right_middle = right_diff_lines[middle_start..right_end].concat();
    let diff = if left_middle.len().saturating_add(right_middle.len()) > 256 * 1024 {
        SimilarDiff::configure()
            .algorithm(Algorithm::Patience)
            .diff_lines(&left_middle, &right_middle)
    } else {
        SimilarDiff::from_lines(&left_middle, &right_middle)
    };
    let changes: Vec<_> = diff.iter_all_changes().collect();

    let added_lines = changes
        .iter()
        .filter(|change| change.tag() == ChangeTag::Insert)
        .count();
    let removed_lines = changes
        .iter()
        .filter(|change| change.tag() == ChangeTag::Delete)
        .count();

    let mut hunks: Vec<TextHunk> = Vec::new();
    let mut truncated = false;
    let mut index = 0usize;
    while index < changes.len() {
        while index < changes.len() && changes[index].tag() == ChangeTag::Equal {
            index += 1;
        }
        if index >= changes.len() {
            break;
        }
        if hunks.len() >= max_hunks {
            truncated = true;
            break;
        }
        let first_change = index;
        let mut last_change = index;
        let mut probe = index + 1;
        while probe < changes.len() {
            if changes[probe].tag() != ChangeTag::Equal {
                last_change = probe;
                probe += 1;
                continue;
            }
            let run_start = probe;
            while probe < changes.len() && changes[probe].tag() == ChangeTag::Equal {
                probe += 1;
            }
            if probe >= changes.len() {
                break;
            }
            // Keep nearby edits in one hunk when their context windows would
            // overlap, matching the previous range-merging behaviour.
            if probe - run_start <= context.saturating_mul(2) {
                last_change = probe;
                probe += 1;
            } else {
                break;
            }
        }

        let slice_start = first_change.saturating_sub(context);
        let slice_end = last_change
            .saturating_add(context)
            .min(changes.len().saturating_sub(1));
        let slice = &changes[slice_start..=slice_end];
        // For a zero-length range (pure insertion/deletion) unified headers
        // point at the line *before* the edit. Count the old/new lines that
        // precede the slice instead of using the first line of the slice.
        let old_before = changes[..slice_start]
            .iter()
            .filter(|change| change.old_index().is_some())
            .count();
        let new_before = changes[..slice_start]
            .iter()
            .filter(|change| change.new_index().is_some())
            .count();
        let old_start = slice
            .iter()
            .find_map(|change| change.old_index())
            .map(|index| index + middle_start + 1)
            .unwrap_or(middle_start + old_before);
        let new_start = slice
            .iter()
            .find_map(|change| change.new_index())
            .map(|index| index + middle_start + 1)
            .unwrap_or(middle_start + new_before);
        let old_len = slice
            .iter()
            .filter(|change| change.old_index().is_some())
            .count();
        let new_len = slice
            .iter()
            .filter(|change| change.new_index().is_some())
            .count();

        let lines = slice
            .iter()
            .map(|change| {
                let tag = match change.tag() {
                    ChangeTag::Equal => TextTag::Equal,
                    ChangeTag::Delete => TextTag::Delete,
                    ChangeTag::Insert => TextTag::Insert,
                };
                let (text, ending) = original_line(
                    change.tag(),
                    change.old_index().map(|index| index + middle_start),
                    change.new_index().map(|index| index + middle_start),
                    &original_left_lines,
                    &original_right_lines,
                );
                TextLine {
                    tag,
                    old_lineno: change.old_index().map(|index| index + middle_start + 1),
                    new_lineno: change.new_index().map(|index| index + middle_start + 1),
                    text,
                    ending,
                    spans: Vec::new(),
                }
            })
            .collect();

        hunks.push(TextHunk {
            old_start,
            old_len,
            new_start,
            new_len,
            lines,
        });
        index = last_change + 1;
    }

    annotate_word_changes(&mut hunks);

    TextDiff {
        format: String::new(),
        encoding_left: String::new(),
        encoding_right: String::new(),
        left_lines: original_left_lines.len(),
        right_lines: original_right_lines.len(),
        left_final_newline: original_left.is_empty() || original_left.ends_with(['\n', '\r']),
        right_final_newline: original_right.is_empty() || original_right.ends_with(['\n', '\r']),
        byte_difference_ratio: byte_difference_ratio(original_left, original_right),
        added_lines,
        removed_lines,
        hunks,
        truncated,
    }
}

/// Pair consecutive deleted/inserted lines inside a hunk and mark the words
/// that actually changed. This mirrors the inline highlighting found in
/// difftastic and Open Diff without requiring a full syntax tree.
fn original_line(
    tag: ChangeTag,
    old_index: Option<usize>,
    new_index: Option<usize>,
    left_lines: &[&str],
    right_lines: &[&str],
) -> (String, LineEnding) {
    let (index, lines) = match tag {
        ChangeTag::Equal => (old_index.or(new_index), left_lines),
        ChangeTag::Delete => (old_index, left_lines),
        ChangeTag::Insert => (new_index, right_lines),
    };
    let Some(line) = index.and_then(|index| lines.get(index)) else {
        return (String::new(), LineEnding::NoNewline);
    };
    let (text, ending) = split_line_ending(line);
    (text.to_string(), ending)
}

fn annotate_word_changes(hunks: &mut [TextHunk]) {
    if hunks.iter().map(|hunk| hunk.lines.len()).sum::<usize>() > 4_000 {
        return;
    }
    for hunk in hunks {
        let mut index = 0;
        while index < hunk.lines.len() {
            if hunk.lines[index].tag != TextTag::Delete {
                index += 1;
                continue;
            }
            let delete_start = index;
            while index < hunk.lines.len() && hunk.lines[index].tag == TextTag::Delete {
                index += 1;
            }
            let delete_end = index;
            let insert_start = index;
            while index < hunk.lines.len() && hunk.lines[index].tag == TextTag::Insert {
                index += 1;
            }
            let insert_end = index;

            let pairs = (delete_end - delete_start).min(insert_end - insert_start);
            for offset in 0..pairs {
                let (old_spans, new_spans) = word_spans(
                    &hunk.lines[delete_start + offset].text,
                    &hunk.lines[insert_start + offset].text,
                );
                hunk.lines[delete_start + offset].spans = old_spans;
                hunk.lines[insert_start + offset].spans = new_spans;
            }
        }
    }
}

fn word_spans(old: &str, new: &str) -> (Vec<InlineSpan>, Vec<InlineSpan>) {
    if old.len() > 4000 || new.len() > 4000 {
        return (Vec::new(), Vec::new());
    }
    let diff = SimilarDiff::from_words(old, new);
    let mut old_spans = Vec::new();
    let mut new_spans = Vec::new();
    for change in diff.iter_all_changes() {
        let text = change.value();
        if text.is_empty() {
            continue;
        }
        match change.tag() {
            ChangeTag::Equal => {
                old_spans.push(InlineSpan {
                    text: text.to_string(),
                    changed: false,
                });
                new_spans.push(InlineSpan {
                    text: text.to_string(),
                    changed: false,
                });
            }
            ChangeTag::Delete => old_spans.push(InlineSpan {
                text: text.to_string(),
                changed: true,
            }),
            ChangeTag::Insert => new_spans.push(InlineSpan {
                text: text.to_string(),
                changed: true,
            }),
        }
    }
    (old_spans, new_spans)
}

#[derive(Debug, Clone)]
pub struct DecodedText {
    pub text: String,
    pub encoding: String,
    pub lossy: bool,
}

/// Decode bytes using BOM detection, UTF-8, then statistical detection.
/// This is what lets Windows/GBK/UTF-16 files compare as text rather than
/// noise.
pub fn decode_text(bytes: &[u8]) -> DecodedText {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8(rest, "UTF-8 (BOM)");
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (text, lossy) = encoding_rs::UTF_16LE.decode_without_bom_handling(rest);
        return DecodedText {
            text: text.into_owned(),
            encoding: "UTF-16LE".to_string(),
            lossy,
        };
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (text, lossy) = encoding_rs::UTF_16BE.decode_without_bom_handling(rest);
        return DecodedText {
            text: text.into_owned(),
            encoding: "UTF-16BE".to_string(),
            lossy,
        };
    }
    if let Some(decoded) = decode_bomless_utf16(bytes) {
        return decoded;
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return DecodedText {
            text: text.to_string(),
            encoding: "UTF-8".to_string(),
            lossy: false,
        };
    }

    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(bytes, true);
    let encoding = detector.guess(None, true);
    let (text, lossy) = encoding.decode_without_bom_handling(bytes);
    DecodedText {
        text: text.into_owned(),
        encoding: encoding.name().to_string(),
        lossy,
    }
}

/// Detect ASCII-heavy UTF-16 files that lack a BOM. This must run before the
/// UTF-8 check because UTF-16 bytes for ASCII text (for example `h\0i\0`) are
/// themselves valid UTF-8 and would otherwise decode with embedded NULs.
fn decode_bomless_utf16(bytes: &[u8]) -> Option<DecodedText> {
    if bytes.len() < 4 || !bytes.len().is_multiple_of(2) || !bytes.contains(&0) {
        return None;
    }
    let units = bytes.len() / 2;
    let mut even_nuls = 0usize;
    let mut odd_nuls = 0usize;
    for pair in bytes.as_chunks::<2>().0 {
        if pair[0] == 0 {
            even_nuls += 1;
        }
        if pair[1] == 0 {
            odd_nuls += 1;
        }
    }
    // In UTF-16LE ASCII text the high byte (second byte) is NUL; in UTF-16BE
    // it is the first byte. Require a clear, asymmetric alternating-NUL
    // pattern so legacy single-byte text and binary noise are not misread.
    let (encoding, dominant, other) = if odd_nuls > even_nuls {
        (encoding_rs::UTF_16LE, odd_nuls, even_nuls)
    } else if even_nuls > odd_nuls {
        (encoding_rs::UTF_16BE, even_nuls, odd_nuls)
    } else {
        return None;
    };
    if dominant < units.div_ceil(4) || dominant < other.saturating_mul(4) {
        return None;
    }
    let (text, had_errors) = encoding.decode_without_bom_handling(bytes);
    if had_errors
        || text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return None;
    }
    Some(DecodedText {
        text: text.into_owned(),
        encoding: encoding.name().to_string(),
        lossy: false,
    })
}

fn decode_utf8(bytes: &[u8], label: &str) -> DecodedText {
    match std::str::from_utf8(bytes) {
        Ok(text) => DecodedText {
            text: text.to_string(),
            encoding: label.to_string(),
            lossy: false,
        },
        Err(_) => DecodedText {
            text: String::from_utf8_lossy(bytes).into_owned(),
            encoding: label.to_string(),
            lossy: true,
        },
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/text.rs"]
mod tests;
