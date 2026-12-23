use crate::diff::text::decode_text;
use crate::error::Result;
use diffy::{IncompleteHunkStyle, MergeOptions};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct MergeResult {
    pub text: String,
    pub clean: bool,
}

pub fn merge_text(base: &[u8], left: &[u8], right: &[u8]) -> MergeResult {
    let base = decode_text(base).text;
    let left = decode_text(left).text;
    let right = decode_text(right).text;
    let mut options = MergeOptions::new();
    // Keep every conflict marker on its own line even when a conflicting
    // hunk ends in an incomplete (no trailing newline) line.
    options.set_incomplete_hunk_style(IncompleteHunkStyle::Git);
    let use_crlf = uses_only_crlf(&[&base, &left, &right]);
    match options.merge(&base, &left, &right) {
        Ok(text) => MergeResult {
            text: maybe_restore_crlf(text, use_crlf),
            clean: true,
        },
        Err(text) => MergeResult {
            text: maybe_restore_crlf(text, use_crlf),
            clean: false,
        },
    }
}

/// Detect inputs that exclusively use CRLF line endings. `diffy` synthesizes
/// conflict marker newlines as `\n`, so those need to be converted back to
/// CRLF to avoid mixing line endings in the merged output.
fn uses_only_crlf(texts: &[&str]) -> bool {
    let mut saw_crlf = false;
    for text in texts {
        let bytes = text.as_bytes();
        for (index, byte) in bytes.iter().enumerate() {
            if *byte != b'\n' {
                continue;
            }
            if index > 0 && bytes[index - 1] == b'\r' {
                saw_crlf = true;
            } else {
                return false;
            }
        }
    }
    saw_crlf
}

fn maybe_restore_crlf(text: String, use_crlf: bool) -> String {
    if !use_crlf || !text.contains('\n') {
        return text;
    }
    let mut output = String::with_capacity(text.len() + 64);
    let mut previous = None;
    for character in text.chars() {
        if character == '\n' && previous != Some('\r') {
            output.push('\r');
        }
        output.push(character);
        previous = Some(character);
    }
    output
}

fn looks_binary(bytes: &[u8]) -> bool {
    // UTF-16 text (with or without a BOM) legitimately contains NUL bytes.
    // Reuse the conservative content detector so merge accepts exactly the
    // NUL-containing inputs that the text decoder treats as UTF-16 text.
    bytes.contains(&0) && !crate::detect::looks_like_text(bytes)
}

pub fn merge_files(base: &Path, left: &Path, right: &Path) -> Result<MergeResult> {
    let base_bytes = std::fs::read(base)?;
    let left_bytes = std::fs::read(left)?;
    let right_bytes = std::fs::read(right)?;
    if [
        (base, &base_bytes),
        (left, &left_bytes),
        (right, &right_bytes),
    ]
    .iter()
    .any(|(_, bytes)| looks_binary(bytes))
    {
        return Err(crate::error::DiffError::Invalid(
            "three-way merge supports text files only; binary inputs are not supported".to_string(),
        ));
    }
    if base
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("ipynb"))
    {
        let merged = crate::diff::notebook::merge_notebooks(&base_bytes, &left_bytes, &right_bytes)
            .map_err(crate::error::DiffError::Invalid)?;
        return Ok(MergeResult {
            text: merged.text,
            clean: merged.clean,
        });
    }
    Ok(merge_text(&base_bytes, &left_bytes, &right_bytes))
}

#[cfg(test)]
#[path = "../tests/unit/merge.rs"]
mod tests;
