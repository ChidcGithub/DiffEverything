use crate::diff::text::decode_text;
use crate::error::Result;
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
    match diffy::merge(&base, &left, &right) {
        Ok(text) => MergeResult { text, clean: true },
        Err(text) => MergeResult { text, clean: false },
    }
}

fn looks_binary(bytes: &[u8]) -> bool {
    // UTF-16 text legitimately contains NUL bytes; accept it when it carries
    // a BOM, otherwise NUL is a strong binary signal.
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    bytes.contains(&0)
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
