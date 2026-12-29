pub mod ansi;
pub mod html;
pub mod json;
pub mod markdown;
pub mod unified;

use crate::model::{
    AnimatedImageDiff, ComparisonCompleteness, DecompilationDiff, DiffBody, DiffNode, DiffReport,
    ImageFrameDiff, ImageFrameInfo, Summary,
};
use std::borrow::Cow;
use std::collections::BTreeMap;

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

/// A specific notice for input-skipping truncation, naming the limit category
/// (entry/depth/size/budget/row/page/scan) instead of using one generic phrase.
pub fn input_truncation_notice(report: &DiffReport) -> String {
    let categories = input_truncation_categories(report);
    if categories.is_empty() {
        "part of the input was skipped by limits; counts cover only compared entries".to_string()
    } else {
        format!(
            "part of the input was skipped by limits: {}; counts cover only compared entries",
            categories.join(", ")
        )
    }
}

pub fn input_truncation_categories(report: &DiffReport) -> Vec<&'static str> {
    let mut categories = Vec::new();
    for warning in input_truncation_warnings(report) {
        let category = input_truncation_category(warning);
        if !categories.contains(&category) {
            categories.push(category);
        }
    }
    categories
}

fn input_truncation_category(warning: &str) -> &'static str {
    let lower = warning.to_ascii_lowercase();
    if lower.contains("duplicate archive entry") {
        "duplicate archive entries"
    } else if lower.contains("entry limit")
        || lower.contains("entry cap")
        || lower.contains("record limit")
        || lower.contains("archive has ")
    {
        "entry limit"
    } else if lower.contains("depth limit") || lower.contains("recursion limit") {
        "depth limit"
    } else if lower.contains("expanded-bytes budget")
        || lower.contains("expanded-byte budget")
        || lower.contains("budget exhausted")
    {
        "expanded-byte budget"
    } else if lower.contains("row cap")
        || lower.contains("row limit")
        || lower.contains("safe input limit")
    {
        "row limit"
    } else if lower.contains("page limit") {
        "page limit"
    } else if lower.contains("detailed-diff limit")
        || lower.contains("larger than")
        || lower.contains("too large")
        || lower.contains("exceeds its declared size")
        || lower.contains("decompressed contents")
    {
        "size limit"
    } else if lower.contains("walk error")
        || lower.contains("scan stopped")
        || lower.contains("not scanned")
        || lower.contains("could not be compared")
        || lower.contains("not compared")
        || lower.contains("panicked")
        || lower.contains("cannot read")
        || lower.contains("invalid tar")
        || lower.contains("marked incomplete")
    {
        "scan/read incomplete"
    } else if lower.contains("skipped") {
        "skipped entries"
    } else {
        "limit"
    }
}

fn scope_truncation_reason(node: &DiffNode, limit: &str, display: &str) -> String {
    if node.completeness.is_detail_truncated() {
        limit.to_string()
    } else if node.completeness.is_complete() {
        display.to_string()
    } else {
        limit.to_string()
    }
}

fn push_truncation_reason(reasons: &mut Vec<String>, reason: impl Into<String>) {
    let reason = reason.into();
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

/// Specific truncation reasons for a node's body (without decompiled detail).
pub fn body_truncation_reasons(node: &DiffNode) -> Vec<String> {
    let mut reasons = Vec::new();
    let input_truncated = node.completeness.is_input_truncated();
    match &node.body {
        DiffBody::Text(diff) => {
            if input_truncated {
                push_truncation_reason(
                    &mut reasons,
                    if diff.format == "pdf-ocr" {
                        "input skipped: OCR page limit reached"
                    } else {
                        "input skipped: text input limit"
                    },
                );
            }
            if diff.truncated {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "text hunks capped (hunk limit)",
                        "text lines capped by display selection",
                    ),
                );
            }
        }
        DiffBody::Tokens(diff) => {
            if diff.truncated {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "syntax token chunks capped (hunk limit)",
                        "syntax token chunks capped by display selection",
                    ),
                );
            }
        }
        DiffBody::Tree(diff) => {
            if diff.truncated {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "syntax tree chunks capped (hunk limit)",
                        "syntax tree chunks capped by display selection",
                    ),
                );
            }
        }
        DiffBody::Notebook(diff) => {
            if diff.truncated {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "notebook changed cells capped (change limit)",
                        "notebook changed cells capped by display selection",
                    ),
                );
            }
        }
        DiffBody::Structured(diff) => {
            if input_truncated {
                push_truncation_reason(&mut reasons, "input skipped: structured rows/budget limit");
            }
            if diff.truncated {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "structured changes capped (change limit)",
                        "structured changes capped by display selection",
                    ),
                );
            }
        }
        DiffBody::Document(diff) => {
            if diff.input_truncated {
                push_truncation_reason(
                    &mut reasons,
                    "input skipped: oversized document part or budget exhausted",
                );
            }
            if diff.truncated {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "document blocks/tables/media capped (block limit)",
                        "document blocks/tables/media capped by display selection",
                    ),
                );
            }
        }
        DiffBody::Presentation(diff) => {
            if diff.input_truncated {
                push_truncation_reason(
                    &mut reasons,
                    "input skipped: oversized slide media or budget exhausted",
                );
            }
            if diff.truncated {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "slides/shapes capped (slide limit)",
                        "slides/shapes capped by display selection",
                    ),
                );
            }
        }
        DiffBody::Table(diff) => {
            if diff.input_truncated {
                push_truncation_reason(
                    &mut reasons,
                    "input skipped: table input row cap reached before EOF",
                );
            }
            if diff.truncated {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "table changed rows capped (--max-table-rows)",
                        "table changed rows capped by display selection",
                    ),
                );
            }
        }
        DiffBody::Workbook(diff) => {
            if diff.input_truncated {
                push_truncation_reason(
                    &mut reasons,
                    "input skipped: worksheet input range too large",
                );
            }
            if diff.truncated || diff.sheets.iter().any(|sheet| sheet.truncated) {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "workbook changes/cells capped (--max-workbook-cells)",
                        "workbook changes/cells capped by display selection",
                    ),
                );
            }
        }
        DiffBody::Binary(diff) => {
            if diff.truncated {
                if node.completeness.is_complete() && diff.rows.is_empty() && diff.tail.is_none() {
                    push_truncation_reason(
                        &mut reasons,
                        "summary only (detail truncated by --max-file-bytes detailed-diff limit)",
                    );
                } else {
                    push_truncation_reason(
                        &mut reasons,
                        scope_truncation_reason(
                            node,
                            "binary hex rows capped (--max-rows)",
                            "binary hex rows capped by display selection",
                        ),
                    );
                }
            }
        }
        DiffBody::Directory(directory) => {
            if directory.truncated {
                push_truncation_reason(
                    &mut reasons,
                    if input_truncated {
                        "input skipped: directory entries incomplete (entry/depth limit or walk error; see input details)"
                    } else {
                        "directory entries capped by display selection"
                    },
                );
            }
        }
        DiffBody::Archive(archive) => {
            if archive.truncated {
                push_truncation_reason(
                    &mut reasons,
                    if input_truncated {
                        "input skipped: archive entries incomplete (entry/parse/size limit; see input details)"
                    } else {
                        "archive entries capped by display selection"
                    },
                );
            }
        }
        DiffBody::Image(diff) => {
            if diff.regions_truncated {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "changed image regions capped (region limit)",
                        "changed image regions capped by display selection",
                    ),
                );
            }
            if diff
                .animation
                .as_ref()
                .is_some_and(|animation| animation.truncated)
            {
                push_truncation_reason(
                    &mut reasons,
                    if input_truncated {
                        "input skipped: animation frames/pixels capped".to_string()
                    } else {
                        scope_truncation_reason(
                            node,
                            "animation frames/pixels capped (frame limit)",
                            "animation frames capped by display selection",
                        )
                    },
                );
            }
        }
        DiffBody::Audio(diff) => {
            if diff
                .waveform
                .as_ref()
                .is_some_and(|waveform| waveform.truncated)
            {
                push_truncation_reason(
                    &mut reasons,
                    scope_truncation_reason(
                        node,
                        "audio waveform windows capped (window limit)",
                        "audio waveform windows capped by display selection",
                    ),
                );
            }
        }
        DiffBody::OneSided(_)
        | DiffBody::Equal(_)
        | DiffBody::Hash(_)
        | DiffBody::Unsupported(_) => {}
    }
    if input_truncated
        && !reasons
            .iter()
            .any(|reason| reason.starts_with("input skipped"))
        && !matches!(node.body, DiffBody::Unsupported(_))
    {
        push_truncation_reason(&mut reasons, "input skipped by limit");
    }
    if node.completeness.is_detail_truncated()
        && reasons.is_empty()
        && !matches!(node.body, DiffBody::Directory(_) | DiffBody::Archive(_))
    {
        push_truncation_reason(&mut reasons, "detail capped (limit or lossy decoding)");
    }
    reasons
}

pub fn body_truncation_label(node: &DiffNode) -> Option<String> {
    let reasons = body_truncation_reasons(node);
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join("; "))
    }
}

pub fn decompiled_truncation_reasons(
    decompiled: &DecompilationDiff,
    completeness: ComparisonCompleteness,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if decompiled.truncated {
        push_truncation_reason(&mut reasons, "decompiled bodies capped (output limit)");
    }
    if decompiled.text.truncated {
        push_truncation_reason(
            &mut reasons,
            if completeness.is_detail_truncated() {
                "decompiled hunks capped (hunk limit)"
            } else {
                "decompiled hunks capped by display selection"
            },
        );
    }
    reasons
}

pub fn decompiled_truncation_label(
    decompiled: &DecompilationDiff,
    completeness: ComparisonCompleteness,
) -> Option<String> {
    let reasons = decompiled_truncation_reasons(decompiled, completeness);
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join("; "))
    }
}

pub fn node_truncation_reasons(node: &DiffNode) -> Vec<String> {
    let mut reasons = body_truncation_reasons(node);
    if let Some(decompiled) = &node.decompiled {
        for reason in decompiled_truncation_reasons(decompiled, node.completeness) {
            push_truncation_reason(&mut reasons, reason);
        }
    }
    reasons
}

pub fn node_truncation_label(node: &DiffNode) -> Option<String> {
    let reasons = node_truncation_reasons(node);
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join("; "))
    }
}

/// Specific detail-truncation reasons and the affected paths, aggregated for
/// report headers (for example table rows capped vs text hunks capped).
pub fn detail_truncation_details(report: &DiffReport) -> Vec<String> {
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    collect_detail_reasons(&report.root, &mut grouped);
    let mut details = Vec::new();
    for (reason, mut labels) in grouped {
        labels.sort();
        labels.dedup();
        if labels.is_empty() {
            details.push(reason);
        } else {
            let shown = labels.iter().take(3).cloned().collect::<Vec<_>>();
            let suffix = if labels.len() > shown.len() {
                format!(", +{} more", labels.len() - shown.len())
            } else {
                String::new()
            };
            details.push(format!("{reason} [{}]", shown.join(", ")));
            if !suffix.is_empty()
                && let Some(last) = details.last_mut()
            {
                last.push_str(&suffix);
            }
        }
    }
    if report.completeness.is_detail_truncated() && details.is_empty() {
        details.push("report detail capped (limit or lossy decoding)".to_string());
    }
    details
}

fn collect_detail_reasons(node: &DiffNode, grouped: &mut BTreeMap<String, Vec<String>>) {
    for reason in node_truncation_reasons(node) {
        if reason.starts_with("input skipped") {
            continue;
        }
        grouped
            .entry(reason)
            .or_default()
            .push(display_node_label(node));
    }
    match &node.body {
        DiffBody::Directory(directory) => {
            for entry in &directory.entries {
                collect_detail_reasons(entry, grouped);
            }
        }
        DiffBody::Archive(archive) => {
            for entry in &archive.entries {
                collect_detail_reasons(entry, grouped);
            }
        }
        _ => {}
    }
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
        "recursion limit",
        "could not be compared",
        "parts could not",
        "scan stopped",
        "only the first",
        "archive has ",
        "marked incomplete",
        "panicked",
        "exceeds its declared size",
        "detailed-diff limit",
        "walk error",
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
            ", frames/pixels capped"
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

#[cfg(test)]
#[path = "../../tests/unit/render_truncation.rs"]
mod truncation_tests;
