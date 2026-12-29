use crate::model::*;
use crate::render::{
    body_truncation_label, changed_entries, decompiled_truncation_label, detail_truncation_details,
    display_node_label, display_path, input_truncation_details, input_truncation_notice,
    sanitize_controls, summary_parts_for,
};
use std::fmt::Write;

/// GNU-style unified output for text nodes. Non-text leaves get a short
/// machine-friendly note so the format remains usable in pipelines.
pub fn render(report: &DiffReport) -> String {
    let mut out = String::new();
    if report.completeness.is_input_truncated() {
        let _ = writeln!(
            out,
            "# input truncated: {}",
            sanitize_controls(&input_truncation_notice(report))
        );
        for detail in input_truncation_details(report) {
            let _ = writeln!(out, "# input: {}", sanitize_controls(&detail));
        }
    } else if report.completeness.is_detail_truncated() {
        let _ = writeln!(
            out,
            "# detail truncated: all input was compared; some report detail was capped by limits"
        );
        for detail in detail_truncation_details(report) {
            let _ = writeln!(out, "# detail: {}", sanitize_controls(&detail));
        }
    }
    render_node(&report.root, report, &mut out);
    if let Some(decompiled) = &report.decompiled {
        let _ = writeln!(out, "--- {} (decompiled)", report.left.path);
        let _ = writeln!(out, "+++ {} (decompiled)", report.right.path);
        if let Some(reason) = decompiled_truncation_label(decompiled, report.completeness) {
            let _ = writeln!(
                out,
                "# decompiled diff truncated: {}",
                sanitize_controls(&reason)
            );
        }
        for hunk in &decompiled.text.hunks {
            let _ = writeln!(
                out,
                "@@ -{},{} +{},{} @@",
                hunk.old_start, hunk.old_len, hunk.new_start, hunk.new_len
            );
            for line in &hunk.lines {
                let prefix = match line.tag {
                    TextTag::Equal => ' ',
                    TextTag::Delete => '-',
                    TextTag::Insert => '+',
                };
                write_unified_line(
                    &mut out,
                    line,
                    prefix,
                    decompiled.text.left_lines,
                    decompiled.text.right_lines,
                    decompiled.text.left_final_newline,
                    decompiled.text.right_final_newline,
                );
            }
        }
    }
    if out.is_empty() {
        if report.status == DiffStatus::Equal {
            out.push_str("No differences\n");
        } else {
            // Filters/head/last may hide every text line while the report is
            // still different. Never claim equality in that case.
            out.push_str("# differences exist; no text detail was selected\n");
        }
    }
    out
}

pub fn render_name_only(report: &DiffReport) -> String {
    let entries = changed_entries(&report.root);
    if entries.is_empty() {
        return "# no differences\n".to_string();
    }
    let mut out = String::new();
    for (marker, path) in entries {
        if path == "<root>" {
            let _ = writeln!(
                out,
                "# {marker} {} -> {}",
                sanitize_controls(&report.left.path),
                sanitize_controls(&report.right.path)
            );
        } else {
            let _ = writeln!(out, "# {marker} {}", sanitize_controls(&path));
        }
    }
    out
}

pub fn render_summary(report: &DiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# DiffEverything summary");
    let _ = writeln!(out, "# status: {}", report.status.label());
    let _ = writeln!(
        out,
        "# {}",
        sanitize_controls(&summary_parts_for(report).join(" | "))
    );
    if report.completeness.is_input_truncated() {
        for detail in input_truncation_details(report) {
            let _ = writeln!(out, "# input: {}", sanitize_controls(&detail));
        }
    } else if report.completeness.is_detail_truncated() {
        for detail in detail_truncation_details(report) {
            let _ = writeln!(out, "# detail: {}", sanitize_controls(&detail));
        }
    }
    let entries = changed_entries(&report.root);
    if !entries.is_empty() {
        let _ = writeln!(out, "# changed paths:");
        for (marker, path) in entries {
            if path == "<root>" {
                let _ = writeln!(
                    out,
                    "# {marker} {} -> {}",
                    sanitize_controls(&report.left.path),
                    sanitize_controls(&report.right.path)
                );
            } else {
                let _ = writeln!(out, "# {marker} {}", sanitize_controls(&path));
            }
        }
    }
    out
}

fn write_unified_line(
    out: &mut String,
    line: &TextLine,
    prefix: char,
    left_lines: usize,
    right_lines: usize,
    left_final_newline: bool,
    right_final_newline: bool,
) {
    out.push(prefix);
    out.push_str(&line.text);
    out.push_str(line.ending.patch_terminator());
    let old_missing =
        line.tag != TextTag::Insert && line.old_lineno == Some(left_lines) && !left_final_newline;
    let new_missing =
        line.tag != TextTag::Delete && line.new_lineno == Some(right_lines) && !right_final_newline;
    if old_missing || new_missing {
        let _ = writeln!(out, "\\ No newline at end of file");
    }
}

fn render_node(node: &DiffNode, report: &DiffReport, out: &mut String) {
    match &node.body {
        DiffBody::Text(diff) => {
            if diff.added_lines == 0 && diff.removed_lines == 0 {
                return;
            }
            let (left_path, right_path) = paths(node, report);
            let _ = writeln!(out, "--- {left_path}");
            let _ = writeln!(out, "+++ {right_path}");
            if let Some(reason) = body_truncation_label(node) {
                let _ = writeln!(out, "# text diff truncated: {}", sanitize_controls(&reason));
            }
            for hunk in &diff.hunks {
                let _ = writeln!(
                    out,
                    "@@ -{},{} +{},{} @@",
                    hunk.old_start, hunk.old_len, hunk.new_start, hunk.new_len
                );
                for line in &hunk.lines {
                    let prefix = match line.tag {
                        TextTag::Equal => ' ',
                        TextTag::Delete => '-',
                        TextTag::Insert => '+',
                    };
                    write_unified_line(
                        out,
                        line,
                        prefix,
                        diff.left_lines,
                        diff.right_lines,
                        diff.left_final_newline,
                        diff.right_final_newline,
                    );
                }
            }
        }
        DiffBody::Directory(directory) => {
            if let Some(reason) = body_truncation_label(node) {
                let _ = writeln!(
                    out,
                    "# directory comparison truncated ({}): {}",
                    display_path(&node.label),
                    sanitize_controls(&reason)
                );
            }
            for entry in &directory.entries {
                render_node(entry, report, out);
            }
        }
        DiffBody::Archive(archive) => {
            if let Some(reason) = body_truncation_label(node) {
                let _ = writeln!(
                    out,
                    "# archive comparison truncated ({}): {}",
                    display_path(&node.label),
                    sanitize_controls(&reason)
                );
            }
            for entry in &archive.entries {
                render_node(entry, report, out);
            }
        }
        DiffBody::OneSided(info) => {
            let side = match info.side {
                PresenceSide::LeftOnly => "left",
                PresenceSide::RightOnly => "right",
            };
            let _ = writeln!(
                out,
                "Only in {side}: {} ({}, {} bytes)",
                display_path(&node.label),
                info.kind.label(),
                info.size
            );
        }
        DiffBody::Binary(_) => {
            let (left_path, right_path) = paths(node, report);
            let _ = writeln!(out, "Binary files {left_path} and {right_path} differ");
            if let Some(reason) = body_truncation_label(node) {
                let _ = writeln!(
                    out,
                    "# binary diff truncated: {}",
                    sanitize_controls(&reason)
                );
            }
        }
        DiffBody::Image(_)
        | DiffBody::Structured(_)
        | DiffBody::Document(_)
        | DiffBody::Presentation(_)
        | DiffBody::Table(_)
        | DiffBody::Workbook(_)
        | DiffBody::Tokens(_)
        | DiffBody::Tree(_)
        | DiffBody::Notebook(_)
        | DiffBody::Audio(_) => {
            let (left_path, right_path) = paths(node, report);
            let _ = writeln!(
                out,
                "# {} diff between {left_path} and {right_path}; use --format ansi/json for details",
                body_name(&node.body)
            );
            if let Some(reason) = body_truncation_label(node) {
                let _ = writeln!(
                    out,
                    "# {} comparison truncated: {}",
                    body_name(&node.body),
                    sanitize_controls(&reason)
                );
            }
        }
        DiffBody::Hash(diff) => {
            let _ = writeln!(
                out,
                "# {} ({} bits, {}):",
                diff.algorithm,
                diff.bits,
                if diff.equal { "equal" } else { "different" }
            );
            let _ = writeln!(out, "# left  {}: {}", diff.algorithm, diff.left);
            let _ = writeln!(out, "# right {}: {}", diff.algorithm, diff.right);
        }
        DiffBody::Unsupported(info) => {
            let _ = writeln!(out, "# {}: {}", display_path(&node.label), info.note);
        }
        DiffBody::Equal(_) => {
            if node.renamed_from.is_some() {
                let _ = writeln!(out, "Renamed: {}", display_node_label(node));
            }
        }
    }
    if let Some(decompiled) = &node.decompiled {
        let _ = writeln!(out, "--- {} (decompiled)", node.label);
        let _ = writeln!(out, "+++ {} (decompiled)", node.label);
        if let Some(reason) = decompiled_truncation_label(decompiled, node.completeness) {
            let _ = writeln!(
                out,
                "# decompiled diff truncated: {}",
                sanitize_controls(&reason)
            );
        }
        for hunk in &decompiled.text.hunks {
            let _ = writeln!(
                out,
                "@@ -{},{} +{},{} @@",
                hunk.old_start, hunk.old_len, hunk.new_start, hunk.new_len
            );
            for line in &hunk.lines {
                let prefix = match line.tag {
                    TextTag::Equal => ' ',
                    TextTag::Delete => '-',
                    TextTag::Insert => '+',
                };
                write_unified_line(
                    out,
                    line,
                    prefix,
                    decompiled.text.left_lines,
                    decompiled.text.right_lines,
                    decompiled.text.left_final_newline,
                    decompiled.text.right_final_newline,
                );
            }
        }
    }
}

fn paths(node: &DiffNode, report: &DiffReport) -> (String, String) {
    if node.label.is_empty() {
        (report.left.path.clone(), report.right.path.clone())
    } else {
        (format!("a/{}", node.label), format!("b/{}", node.label))
    }
}

fn body_name(body: &DiffBody) -> &'static str {
    match body {
        DiffBody::Text(_) => "text",
        DiffBody::Tokens(_) => "syntax token",
        DiffBody::Tree(_) => "syntax tree",
        DiffBody::Notebook(_) => "notebook",
        DiffBody::Audio(_) => "audio",
        DiffBody::Structured(_) => "structured",
        DiffBody::Document(_) => "document",
        DiffBody::Presentation(_) => "presentation",
        DiffBody::Table(_) => "table",
        DiffBody::Workbook(_) => "workbook",
        DiffBody::Image(_) => "image",
        DiffBody::Binary(_) => "binary",
        DiffBody::Directory(_) => "directory",
        DiffBody::Archive(_) => "archive",
        DiffBody::OneSided(_) => "one-sided",
        DiffBody::Equal(_) => "equal",
        DiffBody::Hash(_) => "hash",
        DiffBody::Unsupported(_) => "unsupported",
    }
}
