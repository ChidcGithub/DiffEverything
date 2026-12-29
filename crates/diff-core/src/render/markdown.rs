use crate::model::*;
use crate::render::{
    body_truncation_label, changed_entries, decompiled_truncation_label, detail_truncation_details,
    display_node_label, display_path, display_title, human_size, image_animation_summary,
    image_changed_frame_lines, input_truncation_details, input_truncation_notice,
    summary_parts_for, truncate_chars,
};
use std::fmt::Write;

fn truncation_suffix(node: &DiffNode) -> String {
    body_truncation_label(node)
        .map(|reason| format!(" ({})", escape_inline(&reason)))
        .unwrap_or_default()
}

pub fn render(report: &DiffReport) -> String {
    render_impl(report, false, false)
}

pub fn render_summary(report: &DiffReport) -> String {
    render_impl(report, true, false)
}

pub fn render_with_verdict(report: &DiffReport, show_verdict: bool) -> String {
    render_impl(report, false, show_verdict)
}

pub fn render_summary_with_verdict(report: &DiffReport, show_verdict: bool) -> String {
    render_impl(report, true, show_verdict)
}

pub fn render_name_only(report: &DiffReport) -> String {
    let entries = changed_entries(&report.root);
    if entries.is_empty() {
        return "no differences\n".to_string();
    }
    let mut out = String::new();
    for (marker, path) in entries {
        if path == "<root>" {
            let _ = writeln!(
                out,
                "- `{marker}` {} -> {}",
                inline_code(&report.left.path),
                inline_code(&report.right.path)
            );
        } else {
            let _ = writeln!(out, "- `{marker}` {}", escape_inline(&path));
        }
    }
    out
}

fn render_impl(report: &DiffReport, summary_only: bool, show_verdict: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# DiffEverything report\n");
    let _ = writeln!(out, "| Field | Value |");
    let _ = writeln!(out, "|---|---|");
    let _ = writeln!(
        out,
        "| Left | {} ({}, {}) |",
        inline_code(&report.left.path),
        report.left.kind.label(),
        human_size(report.left.size)
    );
    let _ = writeln!(
        out,
        "| Right | {} ({}, {}) |",
        inline_code(&report.right.path),
        report.right.kind.label(),
        human_size(report.right.size)
    );
    let _ = writeln!(out, "| Status | **{}** |", report.status.label());
    if report.completeness.is_input_truncated() {
        let _ = writeln!(
            out,
            "| Completeness | **TRUNCATED** ({}) |",
            escape_inline(&input_truncation_notice(report))
        );
    } else if report.completeness.is_detail_truncated() {
        let _ = writeln!(
            out,
            "| Completeness | **DETAIL TRUNCATED** (all input was compared; some report detail was capped by limits) |"
        );
    }
    if show_verdict || report.completely_different {
        let _ = writeln!(out, "| Result | **{}** |", report.verdict_text());
    }
    let _ = writeln!(out, "| Elapsed | {} ms |", report.elapsed_ms);
    let _ = writeln!(
        out,
        "\n**Summary:** {}\n",
        summary_parts_for(report).join(" | ")
    );
    if report.completeness.is_input_truncated() && !input_truncation_details(report).is_empty() {
        let _ = writeln!(out, "**Input truncated:**\n");
        for detail in input_truncation_details(report) {
            let _ = writeln!(out, "- {}", truncate_chars(&detail, 500));
        }
        let _ = writeln!(out);
    } else if report.completeness.is_detail_truncated() {
        let details = detail_truncation_details(report);
        if !details.is_empty() {
            let _ = writeln!(out, "**Detail truncated:**\n");
            for detail in details {
                let _ = writeln!(out, "- {}", truncate_chars(&detail, 500));
            }
            let _ = writeln!(out);
        }
    }

    if summary_only {
        let entries = changed_entries(&report.root);
        if !entries.is_empty() {
            let _ = writeln!(out, "\n## Changed paths\n");
            for (marker, path) in entries {
                if path == "<root>" {
                    let _ = writeln!(
                        out,
                        "- `{marker}` {} -> {}",
                        inline_code(&report.left.path),
                        inline_code(&report.right.path)
                    );
                } else {
                    let _ = writeln!(out, "- `{marker}` {}", escape_inline(&path));
                }
            }
        }
    } else {
        render_node(&report.root, 2, &mut out);
    }

    if !summary_only && let Some(decompiled) = &report.decompiled {
        let _ = writeln!(out, "\n## Decompiled code\n");
        let _ = writeln!(
            out,
            "`{}`: +{} / -{} lines{}\n",
            decompiled.tool,
            decompiled.text.added_lines,
            decompiled.text.removed_lines,
            decompiled_truncation_label(decompiled, report.completeness)
                .map(|reason| format!(" ({})", escape_inline(&reason)))
                .unwrap_or_default()
        );
        let mut block = String::new();
        for hunk in &decompiled.text.hunks {
            let _ = writeln!(
                block,
                "@@ -{},{} +{},{} @@",
                hunk.old_start, hunk.old_len, hunk.new_start, hunk.new_len
            );
            for line in &hunk.lines {
                let prefix = match line.tag {
                    TextTag::Equal => ' ',
                    TextTag::Delete => '-',
                    TextTag::Insert => '+',
                };
                let _ = writeln!(block, "{prefix}{}", line.text);
            }
        }
        write_fenced(&mut out, "diff", &block);
    }

    if !report.warnings.is_empty() {
        let _ = writeln!(out, "\n## Warnings\n");
        for warning in &report.warnings {
            let _ = writeln!(out, "- {}", truncate_chars(warning, 500));
        }
    }

    out
}

/// Write a fenced code block whose fence is longer than every backtick run
/// that could close the block. A context line containing ``` otherwise
/// terminates the fence and lets untrusted content escape into Markdown/HTML.
/// Escape HTML metacharacters in text that Markdown renderers treat as raw
/// inline HTML (headings, bold labels, list items).
fn escape_inline(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Wrap arbitrary text in an inline code span using a backtick delimiter that
/// cannot be closed by backticks inside the text.
fn inline_code(text: &str) -> String {
    let mut longest = 0usize;
    let mut current = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    let fence = "`".repeat((longest + 1).max(1));
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

fn write_fenced(out: &mut String, language: &str, content: &str) {
    let mut width = 3usize;
    for line in content.lines() {
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent <= 3 {
            let ticks = line[indent..].chars().take_while(|ch| *ch == '`').count();
            width = width.max(ticks + 1);
        }
    }
    let fence = "`".repeat(width);
    let _ = writeln!(out, "{fence}{language}");
    out.push_str(content);
    if !content.ends_with('\n') {
        out.push('\n');
    }
    let _ = writeln!(out, "{fence}");
}

fn render_node(node: &DiffNode, level: usize, out: &mut String) {
    let heading = "#".repeat(level.min(6));
    match &node.body {
        DiffBody::Text(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "{} diff: **+{} / -{}** lines{}",
                diff.format,
                diff.added_lines,
                diff.removed_lines,
                truncation_suffix(node)
            );
            let mut block = String::new();
            for hunk in &diff.hunks {
                let _ = writeln!(
                    block,
                    "@@ -{},{} +{},{} @@",
                    hunk.old_start, hunk.old_len, hunk.new_start, hunk.new_len
                );
                for line in &hunk.lines {
                    let prefix = match line.tag {
                        TextTag::Equal => ' ',
                        TextTag::Delete => '-',
                        TextTag::Insert => '+',
                    };
                    let _ = writeln!(block, "{prefix}{}", render_text_line(line));
                }
            }
            out.push('\n');
            write_fenced(out, "diff", &block);
            out.push('\n');
        }
        DiffBody::Tokens(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "Syntax token diff ({}): **+{} / -{}** tokens{}",
                diff.language,
                diff.added_tokens,
                diff.removed_tokens,
                truncation_suffix(node)
            );
            let mut block = String::new();
            for chunk in &diff.chunks {
                let prefix = match chunk.tag {
                    TextTag::Equal => ' ',
                    TextTag::Delete => '-',
                    TextTag::Insert => '+',
                };
                let _ = writeln!(block, "{prefix}{}", chunk.text);
            }
            out.push('\n');
            write_fenced(out, "diff", &block);
            out.push('\n');
        }
        DiffBody::Tree(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "Syntax tree diff ({}): **+{} / -{} / ~{} / >{}** nodes{}",
                diff.language,
                diff.added_nodes,
                diff.removed_nodes,
                diff.modified_nodes,
                diff.moved_nodes,
                truncation_suffix(node)
            );
            for chunk in &diff.chunks {
                let marker = match chunk.tag {
                    TreeTag::Added => "+",
                    TreeTag::Removed => "-",
                    TreeTag::Modified => "~",
                    TreeTag::Moved => ">",
                };
                let _ = writeln!(
                    out,
                    "- `{marker}` `{}`: {}",
                    chunk.path,
                    truncate_chars(&chunk.text, 400)
                );
            }
            let _ = writeln!(out);
        }
        DiffBody::Notebook(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "Notebook: **{} -> {} cells**, +{} -{} ~{} moved {}{}",
                diff.left_cells,
                diff.right_cells,
                diff.cells_added,
                diff.cells_removed,
                diff.changed_cells.len(),
                diff.cells_moved,
                truncation_suffix(node)
            );
            for cell in &diff.changed_cells {
                let _ = writeln!(
                    out,
                    "\n**Cell {} [{}]** — {}{}",
                    cell.index,
                    cell.cell_type,
                    if cell.execution_changed {
                        "execution changed; "
                    } else {
                        ""
                    },
                    if cell.outputs_changed {
                        "outputs changed"
                    } else {
                        ""
                    }
                );
                if let Some(source) = &cell.source {
                    let mut block = String::new();
                    for hunk in &source.hunks {
                        let _ = writeln!(
                            block,
                            "@@ -{},{} +{},{} @@",
                            hunk.old_start, hunk.old_len, hunk.new_start, hunk.new_len
                        );
                        for line in &hunk.lines {
                            let prefix = match line.tag {
                                TextTag::Equal => ' ',
                                TextTag::Delete => '-',
                                TextTag::Insert => '+',
                            };
                            let _ = writeln!(block, "{prefix}{}", line.text);
                        }
                    }
                    out.push('\n');
                    write_fenced(out, "diff", &block);
                }
            }
            let _ = writeln!(out);
        }
        DiffBody::Structured(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "{} changes: **{}**{}",
                diff.format.to_uppercase(),
                diff.changes.len(),
                truncation_suffix(node)
            );
            for change in &diff.changes {
                let (marker, verb) = match change.kind {
                    StructuredChangeKind::Added => ("+", "added"),
                    StructuredChangeKind::Removed => ("-", "removed"),
                    StructuredChangeKind::Changed => ("~", "changed"),
                };
                let value = match (&change.left, &change.right) {
                    (Some(left), Some(right)) => {
                        format!("{} -> {}", compact_json(left), compact_json(right))
                    }
                    (Some(left), None) => compact_json(left),
                    (None, Some(right)) => compact_json(right),
                    (None, None) => String::new(),
                };
                let _ = writeln!(
                    out,
                    "- `{marker}` **{}** (`{verb}`){}: {}",
                    escape_inline(&change.path),
                    if change.breaking {
                        " **[breaking]**"
                    } else {
                        ""
                    },
                    inline_code(&truncate_chars(&value, 300))
                );
            }
            for comparison in &diff.numeric_comparisons {
                let mut detail = format!(
                    "{}/{} values changed, max abs delta {:.6}, mean abs delta {:.6}",
                    comparison.changed_values,
                    comparison.compared_elements,
                    comparison.max_abs_delta,
                    comparison.mean_abs_delta
                );
                if let Some(value) = comparison.relative_l2 {
                    detail.push_str(&format!(", relative L2 {value:.6}"));
                }
                if let Some(value) = comparison.cosine_similarity {
                    detail.push_str(&format!(", cosine similarity {value:.6}"));
                }
                if comparison.sampled {
                    detail.push_str(" (sampled)");
                }
                let _ = writeln!(
                    out,
                    "- numeric `{}` (`{}`): {}",
                    escape_inline(&comparison.path),
                    escape_inline(&comparison.dtype),
                    escape_inline(&detail)
                );
            }
            let _ = writeln!(out);
        }
        DiffBody::Document(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "Document diff: **{}**, {} block(s), {} table(s), {} media change(s){}",
                diff.format,
                diff.blocks.len(),
                diff.tables.len(),
                diff.media.len(),
                truncation_suffix(node)
            );
            for field in &diff.metadata {
                let _ = writeln!(
                    out,
                    "- metadata `{}`: `{}` -> `{}`",
                    field.path,
                    field.left.as_deref().unwrap_or("-"),
                    field.right.as_deref().unwrap_or("-")
                );
            }
            if let Some(visual) = &diff.visual {
                let _ = writeln!(
                    out,
                    "\n**PDF visual diff**: {} pages compared, +{} / -{}, {} changed\n",
                    visual.pages_compared,
                    visual.pages_added,
                    visual.pages_removed,
                    visual.changed_pages
                );
                let _ = writeln!(out, "- HTML: `{}`", visual.report_html);
                let _ = writeln!(out, "- JSON: `{}`", visual.report_json);
                for page in visual.pages.iter().filter(|page| page.differing_pixels > 0) {
                    let _ = writeln!(
                        out,
                        "- page {}: {} / {} pixels differ ({:.2}%)",
                        page.page,
                        page.differing_pixels,
                        page.total_pixels,
                        page.diff_ratio * 100.0
                    );
                }
            }
            for block in &diff.blocks {
                let marker = match block.change {
                    ChangeKind::Added => "+",
                    ChangeKind::Removed => "-",
                    ChangeKind::Changed | ChangeKind::Moved => "~",
                };
                let moved = block
                    .moved_from
                    .as_deref()
                    .map(|from| format!(" (moved from `{from}`)"))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "- `{marker}` `{}` [{}]{moved}: {}",
                    block.path,
                    block.kind,
                    truncate_chars(
                        &match block.change {
                            ChangeKind::Added => block.right.clone().unwrap_or_default(),
                            ChangeKind::Removed => block.left.clone().unwrap_or_default(),
                            ChangeKind::Changed | ChangeKind::Moved => format!(
                                "{} -> {}",
                                block.left.as_deref().unwrap_or("-"),
                                block.right.as_deref().unwrap_or("-")
                            ),
                        },
                        300
                    )
                );
            }
            for table in &diff.tables {
                let _ = writeln!(
                    out,
                    "- table `{}`: {} changed row(s)",
                    table.path,
                    table.table.rows.len()
                );
            }
        }
        DiffBody::Presentation(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "Presentation diff: **{}**, {} -> {} slide(s), +{} / -{} / moved {}{}",
                diff.format,
                diff.left_slides,
                diff.right_slides,
                diff.slides_added,
                diff.slides_removed,
                diff.slides_moved,
                truncation_suffix(node)
            );
            for slide in &diff.slides {
                let marker = match slide.change {
                    ChangeKind::Added => "+",
                    ChangeKind::Removed => "-",
                    ChangeKind::Changed | ChangeKind::Moved => "~",
                };
                let position = slide
                    .right_index
                    .or(slide.left_index)
                    .map(|index| index.to_string())
                    .unwrap_or_else(|| "?".to_string());
                let _ = writeln!(
                    out,
                    "- `{marker}` slide {position} **{}**{}",
                    escape_inline(slide.title.as_deref().unwrap_or("(untitled)")),
                    if slide.change == ChangeKind::Moved {
                        " (moved)"
                    } else {
                        ""
                    }
                );
                for shape in &slide.shapes {
                    let marker = match shape.change {
                        ChangeKind::Added => "+",
                        ChangeKind::Removed => "-",
                        ChangeKind::Changed | ChangeKind::Moved => "~",
                    };
                    let _ = writeln!(out, "  - `{marker}` {}", escape_inline(&shape.name));
                }
            }
        }
        DiffBody::Table(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "Table diff: **{} -> {} rows**, {} changed row(s){}",
                diff.left_rows,
                diff.right_rows,
                diff.rows
                    .iter()
                    .filter(|row| matches!(row.kind, RowChangeKind::Changed | RowChangeKind::Moved))
                    .count(),
                truncation_suffix(node)
            );
            if !diff.columns_added.is_empty() {
                let _ = writeln!(out, "- Columns added: {}", diff.columns_added.join(", "));
            }
            if !diff.columns_removed.is_empty() {
                let _ = writeln!(
                    out,
                    "- Columns removed: {}",
                    diff.columns_removed.join(", ")
                );
            }
            for column in &diff.columns_moved {
                let _ = writeln!(
                    out,
                    "- Column **{}** moved: {} -> {}",
                    escape_inline(&column.name),
                    column.left_index,
                    column.right_index
                );
            }
            for row in &diff.rows {
                let (marker, verb) = match row.kind {
                    RowChangeKind::Added => ("+", "added"),
                    RowChangeKind::Removed => ("-", "removed"),
                    RowChangeKind::Changed => ("~", "changed"),
                    RowChangeKind::Moved => ("~", "moved"),
                };
                let cells: Vec<String> = row
                    .cells
                    .iter()
                    .map(|cell| {
                        format!(
                            "{}: {} -> {}",
                            cell.column,
                            cell.left.as_deref().unwrap_or("-"),
                            cell.right.as_deref().unwrap_or("-")
                        )
                    })
                    .collect();
                let _ = writeln!(
                    out,
                    "- `{marker}` **{}** (`{verb}`): {}",
                    escape_inline(&row.key),
                    escape_inline(&truncate_chars(&cells.join("; "), 500))
                );
            }
            let _ = writeln!(out);
        }
        DiffBody::Workbook(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "Workbook diff: **{} sheet(s)**, {} changed cell(s){}",
                diff.sheets.len()
                    + diff.sheets_added.len()
                    + diff.sheets_removed.len()
                    + diff.sheets_renamed.len(),
                diff.sheets
                    .iter()
                    .map(|sheet| sheet.cells.len())
                    .sum::<usize>(),
                truncation_suffix(node)
            );
            for name in &diff.sheets_added {
                let _ = writeln!(out, "- `+` sheet **{}** added", escape_inline(name));
            }
            for name in &diff.sheets_removed {
                let _ = writeln!(out, "- `-` sheet **{}** removed", escape_inline(name));
            }
            for sheet in &diff.sheets_moved {
                let _ = writeln!(
                    out,
                    "- `~` sheet **{}** moved: {} -> {}",
                    escape_inline(&sheet.name),
                    sheet.left_index,
                    sheet.right_index
                );
            }
            for rename in &diff.sheets_renamed {
                let _ = writeln!(
                    out,
                    "- `~` sheet **{}** renamed to **{}**",
                    escape_inline(&rename.from),
                    escape_inline(&rename.to)
                );
            }
            for name in &diff.defined_names {
                let _ = writeln!(
                    out,
                    "- `~` defined name **{}**: `{}` -> `{}`",
                    escape_inline(&name.path),
                    name.left.as_deref().unwrap_or("-"),
                    name.right.as_deref().unwrap_or("-")
                );
            }
            for sheet in &diff.sheets {
                if sheet.cells.is_empty()
                    && sheet.rows_moved.is_empty()
                    && sheet.columns_moved.is_empty()
                    && sheet.left_hidden == sheet.right_hidden
                    && sheet.merges_added.is_empty()
                    && sheet.merges_removed.is_empty()
                    && sheet.hidden_dimensions.is_empty()
                    && sheet.drawings_added.is_empty()
                    && sheet.drawings_removed.is_empty()
                    && sheet.chart_changes.is_empty()
                    && sheet.conditional_formats_added.is_empty()
                    && sheet.conditional_formats_removed.is_empty()
                {
                    continue;
                }
                let hidden = if sheet.left_hidden != sheet.right_hidden {
                    if sheet.right_hidden {
                        " (hidden on right)"
                    } else {
                        " (hidden on left)"
                    }
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "\n**Sheet {}** ({}x{} -> {}x{}){hidden}",
                    sheet.name,
                    sheet.left_rows,
                    sheet.left_columns,
                    sheet.right_rows,
                    sheet.right_columns
                );
                for row in &sheet.rows_moved {
                    let _ = writeln!(
                        out,
                        "- `~` row {} moved to row {}",
                        row.left_row, row.right_row
                    );
                }
                for column in &sheet.columns_moved {
                    let _ = writeln!(
                        out,
                        "- `~` column {} moved to {}",
                        column.left_column, column.right_column
                    );
                }
                for merge in &sheet.merges_added {
                    let _ = writeln!(out, "- `+` merge `{merge}`");
                }
                for merge in &sheet.merges_removed {
                    let _ = writeln!(out, "- `-` merge `{merge}`");
                }
                for dimension in &sheet.hidden_dimensions {
                    let _ = writeln!(
                        out,
                        "- `~` {}: `{}` -> `{}`",
                        dimension.path,
                        dimension.left.as_deref().unwrap_or("-"),
                        dimension.right.as_deref().unwrap_or("-")
                    );
                }
                for drawing in &sheet.drawings_added {
                    let _ = writeln!(out, "- `+` drawing `{drawing}`");
                }
                for drawing in &sheet.drawings_removed {
                    let _ = writeln!(out, "- `-` drawing `{drawing}`");
                }
                for change in &sheet.chart_changes {
                    let _ = writeln!(
                        out,
                        "- `~` {}: `{}` -> `{}`",
                        change.path,
                        change.left.as_deref().unwrap_or("-"),
                        change.right.as_deref().unwrap_or("-")
                    );
                }
                for rule in &sheet.conditional_formats_added {
                    let _ = writeln!(out, "- `+` conditional format `{rule}`");
                }
                for rule in &sheet.conditional_formats_removed {
                    let _ = writeln!(out, "- `-` conditional format `{rule}`");
                }
                for cell in &sheet.cells {
                    let formulas = match (&cell.left_formula, &cell.right_formula) {
                        (Some(left), Some(right)) => {
                            format!(" [formula {left} -> {right}]")
                        }
                        (Some(left), None) => format!(" [formula {left}]"),
                        (None, Some(right)) => format!(" [formula {right}]"),
                        (None, None) => String::new(),
                    };
                    let _ = writeln!(
                        out,
                        "- `{}`: `{}` -> `{}`{}",
                        cell.column,
                        cell.left.as_deref().unwrap_or("-"),
                        cell.right.as_deref().unwrap_or("-"),
                        formulas
                    );
                }
            }
            let _ = writeln!(out);
        }
        DiffBody::Image(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}{}\n",
                escape_inline(&display_title(&node.label)),
                truncation_suffix(node)
            );
            let _ = writeln!(
                out,
                "- Dimensions: {}x{} -> {}x{}",
                diff.left_width, diff.left_height, diff.right_width, diff.right_height
            );
            let _ = writeln!(
                out,
                "- Differing pixels: **{} / {} ({:.2}%)**",
                diff.differing_pixels,
                diff.total_pixels,
                diff.diff_ratio * 100.0
            );
            let _ = writeln!(out, "- Max channel delta: {}", diff.max_channel_delta);
            if let Some(bbox) = diff.bounding_box {
                let _ = writeln!(
                    out,
                    "- Bounding box: ({}, {}) {}x{}",
                    bbox.x, bbox.y, bbox.width, bbox.height
                );
            }
            if !diff.regions.is_empty() {
                let sample: Vec<String> = diff
                    .regions
                    .iter()
                    .take(3)
                    .map(|region| {
                        format!(
                            "({}, {}) {}x{}",
                            region.x, region.y, region.width, region.height
                        )
                    })
                    .collect();
                let _ = writeln!(
                    out,
                    "- Changed regions: **{}**{}{}",
                    diff.regions.len(),
                    if sample.is_empty() { "" } else { ": " },
                    sample.join("; ")
                );
            }
            for field in &diff.metadata {
                let _ = writeln!(
                    out,
                    "- `{}`: `{}` -> `{}`",
                    escape_inline(&field.path),
                    escape_inline(field.left.as_deref().unwrap_or("-")),
                    escape_inline(field.right.as_deref().unwrap_or("-"))
                );
            }
            if diff.metadata_only {
                let _ = writeln!(
                    out,
                    "- Comparison: **metadata only** (pixel decoding unavailable)"
                );
            }
            if let Some(animation) = &diff.animation {
                let _ = writeln!(
                    out,
                    "- Animation: {}",
                    escape_inline(&image_animation_summary(animation))
                );
                for line in image_changed_frame_lines(animation, 8) {
                    let _ = writeln!(out, "- {}", escape_inline(&line));
                }
            }
            let _ = writeln!(out);
        }
        DiffBody::Audio(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}{}\n",
                escape_inline(&display_title(&node.label)),
                truncation_suffix(node)
            );
            let _ = writeln!(
                out,
                "- Format: {} → {}",
                diff.left_format, diff.right_format
            );
            let _ = writeln!(
                out,
                "- Duration: {} ms → {} ms",
                diff.left_duration_ms, diff.right_duration_ms
            );
            let _ = writeln!(
                out,
                "- Bitrate: {:?} → {:?}",
                diff.left_bitrate, diff.right_bitrate
            );
            let _ = writeln!(
                out,
                "- Sample rate: {:?} → {:?}",
                diff.left_sample_rate, diff.right_sample_rate
            );
            let _ = writeln!(
                out,
                "- Channels: {:?} → {:?}",
                diff.left_channels, diff.right_channels
            );
            if diff.content_differs {
                let _ = writeln!(out, "- Audio content differs");
            }
            if let Some(waveform) = &diff.waveform {
                let _ = writeln!(
                    out,
                    "- Waveform: {} Hz, {} ch, {} ms windows, max delta {:.4}, {} changed",
                    waveform.sample_rate,
                    waveform.channels,
                    waveform.window_ms,
                    waveform.max_delta,
                    waveform.changed_windows,
                );
                if !waveform.left.is_empty() {
                    let _ = writeln!(out, "\n| Window | Left RMS | Right RMS |");
                    let _ = writeln!(out, "|---:|---:|---:|");
                    for (index, (left, right)) in waveform
                        .left
                        .iter()
                        .zip(&waveform.right)
                        .take(16)
                        .enumerate()
                    {
                        let _ = writeln!(out, "| {index} | {left:.4} | {right:.4} |");
                    }
                }
            }
            for tag in &diff.tags {
                let _ = writeln!(
                    out,
                    "- `~{}`: `{}` → `{}`",
                    tag.key,
                    tag.left.as_deref().unwrap_or("-"),
                    tag.right.as_deref().unwrap_or("-")
                );
            }
            let _ = writeln!(out);
        }
        DiffBody::Binary(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(out, "- Size: {} -> {} bytes", diff.left_len, diff.right_len);
            let _ = writeln!(out, "- Differing bytes: **{}**", diff.differing_bytes);
            if let Some(first) = diff.first_difference {
                let _ = writeln!(out, "- First difference: `0x{first:08x}`");
            }
            if let Some(tail) = &diff.tail {
                let _ = writeln!(out, "- Tail: {}", tail.description());
            }
            if let Some(reason) = body_truncation_label(node) {
                let _ = writeln!(out, "- Truncated: {}", escape_inline(&reason));
            }
            if !diff.rows.is_empty() {
                let mut block = String::new();
                for row in &diff.rows {
                    let _ = writeln!(
                        block,
                        "0x{:08x}  left  {}  |{}|",
                        row.offset, row.left_hex, row.left_ascii
                    );
                    let _ = writeln!(
                        block,
                        "            right {}  |{}|",
                        row.right_hex, row.right_ascii
                    );
                }
                out.push('\n');
                write_fenced(out, "text", &block);
            }
            let _ = writeln!(out);
        }
        DiffBody::Directory(directory) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "Directory: **{}** entries{}",
                directory.total_entries,
                truncation_suffix(node)
            );
            render_entries(&directory.entries, level + 1, out);
            let _ = writeln!(out);
        }
        DiffBody::Archive(archive) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "{} archive: **{}** entries{}",
                archive.format,
                archive.total_entries,
                truncation_suffix(node)
            );
            render_entries(&archive.entries, level + 1, out);
            let _ = writeln!(out);
        }
        DiffBody::OneSided(info) => {
            let (marker, side) = match info.side {
                PresenceSide::LeftOnly => ('-', "only in left"),
                PresenceSide::RightOnly => ('+', "only in right"),
            };
            let _ = writeln!(
                out,
                "- `{marker}` **{}** — {} ({}, {})",
                escape_inline(&display_path(&node.label)),
                side,
                info.kind.label(),
                human_size(info.size)
            );
        }
        DiffBody::Hash(diff) => {
            let _ = writeln!(
                out,
                "{heading} {}\n",
                escape_inline(&display_title(&node.label))
            );
            let _ = writeln!(
                out,
                "SHA comparison (`{}`, {} bits): **{}**\n",
                diff.algorithm,
                diff.bits,
                if diff.equal { "equal" } else { "different" }
            );
            let _ = writeln!(
                out,
                "| Side | {} |\n|---|---|\n| Left | `{}` |\n| Right | `{}` |\n",
                diff.algorithm.to_uppercase(),
                diff.left,
                diff.right
            );
        }
        DiffBody::Equal(info) => {
            let marker = if node.renamed_from.is_some() {
                "~"
            } else {
                "="
            };
            let note = if node.renamed_from.is_some() {
                "renamed, content identical"
            } else {
                "equal"
            };
            let _ = writeln!(
                out,
                "- `{marker}` **{}** — {note} ({})",
                escape_inline(&display_node_label(node)),
                info.kind.label()
            );
        }
        DiffBody::Unsupported(info) => {
            let _ = writeln!(
                out,
                "{heading} {}\n\n> Unsupported: {}\n",
                escape_inline(&display_path(&node.label)),
                escape_inline(&info.note)
            );
        }
    }
    if let Some(decompiled) = &node.decompiled {
        let _ = writeln!(out, "{} Decompiled code\n", "#".repeat((level + 1).min(6)));
        let _ = writeln!(
            out,
            "`{}`: +{} / -{} lines{}\n",
            decompiled.tool,
            decompiled.text.added_lines,
            decompiled.text.removed_lines,
            decompiled_truncation_label(decompiled, node.completeness)
                .map(|reason| format!(" ({})", escape_inline(&reason)))
                .unwrap_or_default()
        );
        let mut block = String::new();
        for hunk in &decompiled.text.hunks {
            let _ = writeln!(
                block,
                "@@ -{},{} +{},{} @@",
                hunk.old_start, hunk.old_len, hunk.new_start, hunk.new_len
            );
            for line in &hunk.lines {
                let prefix = match line.tag {
                    TextTag::Equal => ' ',
                    TextTag::Delete => '-',
                    TextTag::Insert => '+',
                };
                let _ = writeln!(block, "{prefix}{}", line.text);
            }
        }
        write_fenced(out, "diff", &block);
    }
}

fn render_entries(entries: &[DiffNode], level: usize, out: &mut String) {
    for entry in entries {
        match &entry.body {
            DiffBody::Equal(_) | DiffBody::OneSided(_) => {
                render_node(entry, level, out);
            }
            _ => {
                render_node(entry, level, out);
            }
        }
    }
}

fn compact_json(value: &serde_json::Value) -> String {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "<invalid>".to_string());
    truncate_chars(&text, 200)
}

fn render_text_line(line: &TextLine) -> String {
    // Inside a fenced diff block Markdown does not render `**` emphasis, so
    // adding it would change the literal text of the compared file.
    line.text.clone()
}
