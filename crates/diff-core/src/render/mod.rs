pub mod ansi;
pub mod html;
pub mod json;
pub mod markdown;
pub mod unified;

use crate::model::{
    AnimatedImageDiff, ComparisonCompleteness, DiffBody, DiffNode, DiffReport, ImageFrameDiff,
    ImageFrameInfo, Summary,
};
use std::borrow::Cow;

#[derive(Debug, Clone, Copy)]
pub struct RenderOptions {
    pub color: bool,
    pub summary_only: bool,
    /// Show the verdict/difference ratio even when it is not a complete change.
    pub show_verdict: bool,
    /// Use the decorated terminal layout (headers, rules and line-number
    /// gutters). Piped/redirected output uses the compact plain layout.
    pub rich: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            color: true,
            summary_only: false,
            show_verdict: false,
            rich: true,
        }
    }
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Replace C0/C1 control characters (except tab) with `?` before writing
/// untrusted paths or file content to a terminal. ANSI escape sequences are
/// control data, not content, and must never reach the terminal raw.
pub fn sanitize_controls(text: &str) -> Cow<'_, str> {
    if !text
        .chars()
        .any(|character| character.is_control() && character != '\t')
    {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .map(|character| {
                if character.is_control() && character != '\t' {
                    '?'
                } else {
                    character
                }
            })
            .collect(),
    )
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let text = sanitize_controls(text);
    if text.chars().count() <= max_chars {
        return text.into_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

pub fn summary_parts(summary: &Summary) -> Vec<String> {
    let mut parts = Vec::new();
    parts.push(format!("{} files/entries compared", summary.files_compared));
    if summary.files_changed > 0 {
        parts.push(format!("{} changed", summary.files_changed));
    }
    if summary.files_added > 0 {
        parts.push(format!("{} added", summary.files_added));
    }
    if summary.files_removed > 0 {
        parts.push(format!("{} removed", summary.files_removed));
    }
    if summary.files_equal > 0 {
        parts.push(format!("{} equal", summary.files_equal));
    }
    if summary.lines_added > 0 || summary.lines_removed > 0 {
        parts.push(format!(
            "+{} -{} lines",
            summary.lines_added, summary.lines_removed
        ));
    }
    if summary.bytes_differing > 0 {
        parts.push(format!("{} bytes differ", summary.bytes_differing));
    }
    if summary.structured_changes > 0 {
        parts.push(format!("{} structured changes", summary.structured_changes));
    }
    if summary.table_rows_added > 0
        || summary.table_rows_removed > 0
        || summary.table_rows_changed > 0
    {
        parts.push(format!(
            "table rows +{} -{} ~{}",
            summary.table_rows_added, summary.table_rows_removed, summary.table_rows_changed
        ));
    }
    if summary.table_cells_changed > 0 {
        parts.push(format!(
            "{} table cells changed",
            summary.table_cells_changed
        ));
    }
    if summary.workbook_cells_changed > 0 {
        parts.push(format!(
            "{} workbook cells changed",
            summary.workbook_cells_changed
        ));
    }
    if summary.tokens_added > 0 || summary.tokens_removed > 0 {
        parts.push(format!(
            "+{} -{} syntax tokens",
            summary.tokens_added, summary.tokens_removed
        ));
    }
    if summary.tree_added > 0
        || summary.tree_removed > 0
        || summary.tree_modified > 0
        || summary.tree_moved > 0
    {
        parts.push(format!(
            "syntax tree +{} -{} ~{} >{}",
            summary.tree_added, summary.tree_removed, summary.tree_modified, summary.tree_moved
        ));
    }
    if summary.notebook_cells_added > 0
        || summary.notebook_cells_removed > 0
        || summary.notebook_cells_changed > 0
    {
        parts.push(format!(
            "notebook cells +{} -{} ~{} moved {}",
            summary.notebook_cells_added,
            summary.notebook_cells_removed,
            summary.notebook_cells_changed,
            summary.notebook_cells_moved
        ));
    }
    if summary.audio_tag_changes > 0 || summary.audio_property_changes > 0 {
        parts.push(format!(
            "audio tags {} properties {}",
            summary.audio_tag_changes, summary.audio_property_changes
        ));
    }
    parts
}

/// Summary counters plus a concise completeness qualifier, so a partial
/// comparison cannot be mistaken for a complete "files compared" count.
pub fn summary_parts_for(report: &DiffReport) -> Vec<String> {
    let mut parts = summary_parts(&report.summary);
    match report.completeness {
        ComparisonCompleteness::Complete => {}
        ComparisonCompleteness::Truncated => {
            parts.push("input truncated by limits; skipped input is not counted".to_string());
        }
        ComparisonCompleteness::DetailTruncated => {
            parts.push("report detail truncated; all input was compared".to_string());
        }
    }
    parts
}

/// Warnings that explain which input limit omitted entries. Used next to the
/// summary as well as in the full warnings list.
pub fn input_truncation_warnings(report: &DiffReport) -> Vec<&str> {
    if !report.completeness.is_input_truncated() {
        return Vec::new();
    }
    report
        .warnings
        .iter()
        .filter(|warning| is_input_limit_warning(warning))
        .map(String::as_str)
        .collect()
}

/// A short reason list shown directly under the summary when input was skipped.
pub fn input_truncation_details(report: &DiffReport) -> Vec<String> {
    input_truncation_warnings(report)
        .into_iter()
        .take(3)
        .map(str::to_string)
        .collect()
}

fn is_input_limit_warning(warning: &str) -> bool {
    let lower = warning.to_ascii_lowercase();
    [
        "entry limit",
        "limit (",
        "limit reached",
        "budget exhausted",
        "not scanned",
        "not compared",
        "were skipped",
        "was skipped",
        "too large",
        "larger than",
        "page limit",
        "row cap",
        "depth limit",
        "could not be compared",
        "parts could not",
        "scan stopped",
        "only the first",
        "archive has ",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Changed leaf paths, with a diff-style marker: `+` added, `-` removed,
/// `~` modified, `!` unsupported.
pub fn changed_entries(root: &DiffNode) -> Vec<(char, String)> {
    let mut out = Vec::new();
    collect_changed(root, &mut out);
    out
}

fn collect_changed(node: &DiffNode, out: &mut Vec<(char, String)>) {
    match &node.body {
        DiffBody::Directory(directory) => {
            for entry in &directory.entries {
                collect_changed(entry, out);
            }
        }
        DiffBody::Archive(archive) => {
            for entry in &archive.entries {
                collect_changed(entry, out);
            }
        }
        DiffBody::OneSided(info) => {
            let marker = if info.side == crate::model::PresenceSide::LeftOnly {
                '-'
            } else {
                '+'
            };
            out.push((marker, display_node_label(node)));
        }
        DiffBody::Unsupported(_) => {
            out.push(('!', display_node_label(node)));
        }
        _ if node.status.is_different() => {
            out.push(('~', display_node_label(node)));
        }
        _ => {}
    }
}

pub fn display_path(label: &str) -> String {
    if label.is_empty() {
        "<root>".to_string()
    } else {
        sanitize_controls(label).into_owned()
    }
}

/// A node path plus its previous path when content was detected as renamed or
/// moved. Kept in one place so every renderer uses the same wording.
pub fn display_node_label(node: &DiffNode) -> String {
    let mut label = display_path(&node.label);
    if let Some(previous) = &node.renamed_from {
        label.push_str(&format!(" (renamed from {})", display_path(previous)));
    }
    label
}

pub fn display_title(label: &str) -> String {
    if label.is_empty() {
        "Diff".to_string()
    } else {
        label.to_string()
    }
}

pub fn marker_for(status: crate::model::DiffStatus) -> char {
    match status {
        crate::model::DiffStatus::Equal => '=',
        crate::model::DiffStatus::Different => '~',
        crate::model::DiffStatus::Unsupported | crate::model::DiffStatus::Error => '!',
    }
}

pub fn image_frame_description(info: Option<&ImageFrameInfo>) -> String {
    let Some(info) = info else {
        return "missing".to_string();
    };
    let mut out = format!(
        "{}x{} at ({}, {}) {}ms",
        info.width, info.height, info.offset_x, info.offset_y, info.duration_ms
    );
    if let Some(disposal) = info.disposal {
        out.push_str(&format!(" disposal={disposal}"));
    }
    if let Some(blend) = info.blend {
        out.push_str(&format!(" blend={blend}"));
    }
    if info.transparent == Some(true) {
        out.push_str(" transparent");
    }
    out
}

pub fn image_frame_line(frame: &ImageFrameDiff) -> String {
    let mut out = format!(
        "frame {}: {} -> {}",
        frame.index + 1,
        image_frame_description(frame.left.as_ref()),
        image_frame_description(frame.right.as_ref())
    );
    if let (Some(differing), Some(total), Some(ratio)) =
        (frame.differing_pixels, frame.total_pixels, frame.diff_ratio)
    {
        out.push_str(&format!(
            "; pixels {differing}/{total} ({:.2}%)",
            ratio * 100.0
        ));
    }
    if !frame.metadata.is_empty() {
        let paths: Vec<&str> = frame
            .metadata
            .iter()
            .take(4)
            .map(|field| field.path.as_str())
            .collect();
        out.push_str(&format!("; metadata changes: {}", paths.join(", ")));
        if frame.metadata.len() > paths.len() {
            out.push_str(&format!(" (+{})", frame.metadata.len() - paths.len()));
        }
    }
    out
}

pub fn image_animation_summary(animation: &AnimatedImageDiff) -> String {
    let formats = match (&animation.left_format, &animation.right_format) {
        (Some(left), Some(right)) if left != right => format!(" ({left} -> {right})"),
        (Some(left), _) => format!(" ({left})"),
        _ => String::new(),
    };
    format!(
        "{} frame(s) -> {} frame(s){}, {} compared, {} changed, decode mode {}, pixels {}/{}{}",
        animation.left_frame_count,
        animation.right_frame_count,
        formats,
        animation.frames_compared,
        animation.frames_changed,
        animation.decode_mode,
        animation.total_differing_pixels,
        animation.total_pixels,
        if animation.truncated {
            ", truncated"
        } else {
            ""
        }
    )
}

pub fn image_changed_frame_lines(animation: &AnimatedImageDiff, max_frames: usize) -> Vec<String> {
    let changed_count = animation
        .frames
        .iter()
        .filter(|frame| frame.changed)
        .count();
    let mut lines: Vec<String> = animation
        .frames
        .iter()
        .filter(|frame| frame.changed)
        .take(max_frames)
        .map(image_frame_line)
        .collect();
    if changed_count > lines.len() {
        lines.push(format!(
            "{} more changed frame(s) omitted",
            changed_count - lines.len()
        ));
    }
    lines
}
