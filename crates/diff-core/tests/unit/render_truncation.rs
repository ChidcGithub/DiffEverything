//! Unit tests for cause-specific truncation labels and notices.

use super::*;
use crate::model::{
    ArchiveDiff, ArtifactInfo, AudioDiff, BinaryDiff, DiffStatus, DirectoryDiff, DocumentDiff,
    FileKind, ImageDiff, TableDiff, TextDiff, WaveformDiff, WorkbookDiff,
};
use crate::render::{ansi, html, markdown, unified};

fn text_diff(format: &str, truncated: bool) -> TextDiff {
    TextDiff {
        format: format.to_string(),
        encoding_left: "utf-8".to_string(),
        encoding_right: "utf-8".to_string(),
        left_lines: 1,
        right_lines: 1,
        left_final_newline: true,
        right_final_newline: true,
        byte_difference_ratio: 0.0,
        added_lines: 0,
        removed_lines: 0,
        hunks: Vec::new(),
        truncated,
    }
}

fn text_node(
    label: &str,
    format: &str,
    truncated: bool,
    completeness: ComparisonCompleteness,
) -> DiffNode {
    DiffNode::new(
        label,
        DiffStatus::Different,
        DiffBody::Text(text_diff(format, truncated)),
    )
    .with_completeness(completeness)
}

fn table_diff(truncated: bool, input_truncated: bool) -> TableDiff {
    TableDiff {
        format: "csv".to_string(),
        delimiter: ',',
        left_rows: 2,
        right_rows: 2,
        columns_added: Vec::new(),
        columns_removed: Vec::new(),
        columns_moved: Vec::new(),
        implicit_key: None,
        rows: Vec::new(),
        duplicate_keys: Vec::new(),
        truncated,
        input_truncated,
        key_missing: false,
    }
}

fn binary_diff(truncated: bool) -> BinaryDiff {
    BinaryDiff {
        left_len: 8,
        right_len: 8,
        differing_bytes: 2,
        first_difference: Some(1),
        rows: Vec::new(),
        tail: None,
        truncated,
    }
}

fn audio_node(waveform_truncated: bool, completeness: ComparisonCompleteness) -> DiffNode {
    DiffNode::new(
        "clip.wav",
        DiffStatus::Different,
        DiffBody::Audio(AudioDiff {
            left_format: "wav".to_string(),
            right_format: "wav".to_string(),
            left_duration_ms: 100,
            right_duration_ms: 100,
            left_bitrate: None,
            right_bitrate: None,
            left_sample_rate: Some(44_100),
            right_sample_rate: Some(44_100),
            left_channels: Some(1),
            right_channels: Some(1),
            tags: Vec::new(),
            content_differs: true,
            waveform: Some(WaveformDiff {
                sample_rate: 44_100,
                channels: 1,
                window_ms: 10,
                left: Vec::new(),
                right: Vec::new(),
                max_delta: 0.5,
                changed_windows: 3,
                truncated: waveform_truncated,
            }),
        }),
    )
    .with_completeness(completeness)
}

fn image_node(
    regions_truncated: bool,
    animation_truncated: Option<bool>,
    completeness: ComparisonCompleteness,
) -> DiffNode {
    let animation = animation_truncated.map(|truncated| AnimatedImageDiff {
        left_format: Some("gif".to_string()),
        right_format: Some("gif".to_string()),
        left_frame_count: 2,
        right_frame_count: 2,
        frames_compared: 2,
        frames_changed: 1,
        total_differing_pixels: 1,
        total_pixels: 8,
        changed_ratio: 0.125,
        decode_mode: "decoded".to_string(),
        truncated,
        frames: Vec::new(),
    });
    DiffNode::new(
        "picture.gif",
        DiffStatus::Different,
        DiffBody::Image(ImageDiff {
            left_width: 2,
            left_height: 2,
            right_width: 2,
            right_height: 2,
            differing_pixels: 1,
            total_pixels: 4,
            diff_ratio: 0.25,
            max_channel_delta: 7,
            bounding_box: None,
            regions: Vec::new(),
            regions_truncated,
            metadata: Vec::new(),
            metadata_only: false,
            animation,
        }),
    )
    .with_completeness(completeness)
}

fn report_with(
    root: DiffNode,
    status: DiffStatus,
    completeness: ComparisonCompleteness,
) -> DiffReport {
    let mut report = DiffReport::new(
        ArtifactInfo {
            path: "left".to_string(),
            kind: FileKind::Binary,
            size: 1,
        },
        ArtifactInfo {
            path: "right".to_string(),
            kind: FileKind::Binary,
            size: 1,
        },
        status,
        Summary::default(),
        root,
    );
    report.completeness = completeness;
    report
}

#[test]
fn body_truncation_labels_name_each_cause_and_format_cap() {
    assert_eq!(
        body_truncation_label(&text_node(
            "notes.txt",
            "text",
            true,
            ComparisonCompleteness::Complete
        ))
        .as_deref(),
        Some("text lines capped by display selection")
    );
    assert_eq!(
        body_truncation_label(&text_node(
            "notes.txt",
            "text",
            true,
            ComparisonCompleteness::DetailTruncated
        ))
        .as_deref(),
        Some("text hunks capped (hunk limit)")
    );
    assert_eq!(
        body_truncation_label(&text_node(
            "scan.pdf",
            "pdf-ocr",
            false,
            ComparisonCompleteness::Truncated
        ))
        .as_deref(),
        Some("input skipped: OCR page limit reached")
    );

    let table_detail = DiffNode::new(
        "data.csv",
        DiffStatus::Different,
        DiffBody::Table(table_diff(true, false)),
    )
    .with_completeness(ComparisonCompleteness::DetailTruncated);
    assert_eq!(
        body_truncation_label(&table_detail).as_deref(),
        Some("table changed rows capped (--max-table-rows)")
    );
    let table_display = DiffNode::new(
        "data.csv",
        DiffStatus::Different,
        DiffBody::Table(table_diff(true, false)),
    );
    assert_eq!(
        body_truncation_label(&table_display).as_deref(),
        Some("table changed rows capped by display selection")
    );
    let table_input = DiffNode::new(
        "data.csv",
        DiffStatus::Different,
        DiffBody::Table(table_diff(false, true)),
    )
    .with_completeness(ComparisonCompleteness::Truncated);
    assert_eq!(
        body_truncation_label(&table_input).as_deref(),
        Some("input skipped: table input row cap reached before EOF")
    );

    let summary_only = DiffNode::new(
        "large.bin",
        DiffStatus::Different,
        DiffBody::Binary(binary_diff(true)),
    );
    assert_eq!(
        body_truncation_label(&summary_only).as_deref(),
        Some("summary only (detail truncated by --max-file-bytes detailed-diff limit)")
    );
    let binary_detail = DiffNode::new(
        "data.bin",
        DiffStatus::Different,
        DiffBody::Binary(binary_diff(true)),
    )
    .with_completeness(ComparisonCompleteness::DetailTruncated);
    assert_eq!(
        body_truncation_label(&binary_detail).as_deref(),
        Some("binary hex rows capped (--max-rows)")
    );

    let image_detail = image_node(true, None, ComparisonCompleteness::DetailTruncated);
    assert_eq!(
        body_truncation_label(&image_detail).as_deref(),
        Some("changed image regions capped (region limit)")
    );
    let animation_display = image_node(false, Some(true), ComparisonCompleteness::Complete);
    assert_eq!(
        body_truncation_label(&animation_display).as_deref(),
        Some("animation frames capped by display selection")
    );
    let animation_input = image_node(false, Some(true), ComparisonCompleteness::Truncated);
    assert_eq!(
        body_truncation_label(&animation_input).as_deref(),
        Some("input skipped: animation frames/pixels capped")
    );

    let waveform_detail = audio_node(true, ComparisonCompleteness::DetailTruncated);
    assert_eq!(
        body_truncation_label(&waveform_detail).as_deref(),
        Some("audio waveform windows capped (window limit)")
    );

    let directory_display = DiffNode::new(
        "dir",
        DiffStatus::Equal,
        DiffBody::Directory(DirectoryDiff {
            entries: Vec::new(),
            total_entries: 1,
            truncated: true,
        }),
    );
    assert_eq!(
        body_truncation_label(&directory_display).as_deref(),
        Some("directory entries capped by display selection")
    );
    let archive_input = DiffNode::new(
        "bundle.zip",
        DiffStatus::Equal,
        DiffBody::Archive(ArchiveDiff {
            format: "zip".to_string(),
            entries: Vec::new(),
            total_entries: 1,
            truncated: true,
        }),
    )
    .with_completeness(ComparisonCompleteness::Truncated);
    let archive_label = body_truncation_label(&archive_input).expect("archive truncation");
    assert!(
        archive_label.contains("input skipped: archive entries incomplete"),
        "{archive_label}"
    );

    let document = DiffNode::new(
        "doc.docx",
        DiffStatus::Different,
        DiffBody::Document(DocumentDiff {
            format: "docx".to_string(),
            left_pages: None,
            right_pages: None,
            metadata: Vec::new(),
            blocks: Vec::new(),
            tables: Vec::new(),
            media: Vec::new(),
            visual: None,
            truncated: true,
            input_truncated: true,
        }),
    )
    .with_completeness(ComparisonCompleteness::Truncated);
    let document_label = body_truncation_label(&document).expect("document truncation");
    assert!(
        document_label.contains("input skipped: oversized document part or budget exhausted"),
        "{document_label}"
    );
    assert!(
        document_label.contains("document blocks/tables/media capped (block limit)"),
        "{document_label}"
    );

    let mut workbook = WorkbookDiff {
        format: "xlsx".to_string(),
        sheets_added: Vec::new(),
        sheets_removed: Vec::new(),
        sheets_moved: Vec::new(),
        sheets_renamed: Vec::new(),
        defined_names: Vec::new(),
        sheets: Vec::new(),
        truncated: false,
        input_truncated: false,
    };
    workbook.sheets.push(crate::model::SheetDiff {
        name: "Sheet1".to_string(),
        left_rows: 1,
        left_columns: 1,
        right_rows: 1,
        right_columns: 1,
        rows_moved: Vec::new(),
        columns_moved: Vec::new(),
        left_hidden: false,
        right_hidden: false,
        merges_added: Vec::new(),
        merges_removed: Vec::new(),
        hidden_dimensions: Vec::new(),
        drawings_added: Vec::new(),
        drawings_removed: Vec::new(),
        chart_changes: Vec::new(),
        conditional_formats_added: Vec::new(),
        conditional_formats_removed: Vec::new(),
        cells: Vec::new(),
        truncated: true,
    });
    let workbook_node = DiffNode::new(
        "book.xlsx",
        DiffStatus::Different,
        DiffBody::Workbook(workbook),
    )
    .with_completeness(ComparisonCompleteness::DetailTruncated);
    assert_eq!(
        body_truncation_label(&workbook_node).as_deref(),
        Some("workbook changes/cells capped (--max-workbook-cells)")
    );
}

#[test]
fn decompiled_truncation_labels_distinguish_bodies_and_hunks() {
    let decompiled = DecompilationDiff {
        tool: "test".to_string(),
        left_lines: 1,
        right_lines: 1,
        truncated: true,
        text: text_diff("text", true),
    };
    assert_eq!(
        decompiled_truncation_label(&decompiled, ComparisonCompleteness::DetailTruncated)
            .as_deref(),
        Some("decompiled bodies capped (output limit); decompiled hunks capped (hunk limit)")
    );
    let display = DecompilationDiff {
        truncated: false,
        text: text_diff("text", true),
        ..decompiled
    };
    assert_eq!(
        decompiled_truncation_label(&display, ComparisonCompleteness::Complete).as_deref(),
        Some("decompiled hunks capped by display selection")
    );
}

#[test]
fn input_truncation_notice_names_limit_categories_and_filters_non_limit_warnings() {
    let mut report = report_with(
        DiffNode::new(
            "root",
            DiffStatus::Equal,
            DiffBody::Equal(crate::model::EqualInfo {
                kind: FileKind::Directory,
                note: "equal".to_string(),
            }),
        ),
        DiffStatus::Equal,
        ComparisonCompleteness::Truncated,
    );
    report.warnings = vec![
        "<root>: tokenization failed (bad); falling back to text diff".to_string(),
        "dir: directory entry limit (2) reached; the scan stopped and the rest was not scanned"
            .to_string(),
        "iso: ISO directory recursion limit reached".to_string(),
        "zip: expanded-bytes budget exhausted (64 bytes); remaining unpacked data is skipped"
            .to_string(),
        "csv: input row cap reached; only the first 10 rows were parsed".to_string(),
        "scan.pdf: OCR page limit (2) reached; later pages were not compared".to_string(),
        "big.bin: file exceeds the 4 byte detailed-diff limit; only a summary is shown"
            .to_string(),
        "archive: duplicate archive entry name a; keeping the last one (archive marked incomplete)"
            .to_string(),
        "walk: directory walk error: denied".to_string(),
        "entry: archive entry a exceeds its declared size".to_string(),
        "doc.docx: remaining document parts were not compared; decompressed contents were not compared because a limit was reached"
            .to_string(),
    ];
    assert_eq!(
        input_truncation_categories(&report),
        vec![
            "entry limit",
            "depth limit",
            "expanded-byte budget",
            "row limit",
            "page limit",
            "size limit",
            "duplicate archive entries",
            "scan/read incomplete",
        ]
    );
    let notice = input_truncation_notice(&report);
    assert!(notice.contains("entry limit"), "{notice}");
    assert!(notice.contains("depth limit"), "{notice}");
    assert!(notice.contains("expanded-byte budget"), "{notice}");
    assert!(notice.contains("row limit"), "{notice}");
    assert!(notice.contains("page limit"), "{notice}");
    assert!(notice.contains("size limit"), "{notice}");
    assert!(notice.contains("duplicate archive entries"), "{notice}");
    assert!(notice.contains("scan/read incomplete"), "{notice}");
    assert!(
        notice.contains("counts cover only compared entries"),
        "{notice}"
    );
    assert!(!notice.contains("tokenization failed"), "{notice}");

    let details = input_truncation_details(&report);
    assert_eq!(details.len(), 3);
    assert!(details[0].contains("directory entry limit"), "{details:?}");
    assert!(details[1].contains("recursion limit"), "{details:?}");
    assert!(details[2].contains("budget exhausted"), "{details:?}");
}

#[test]
fn detail_truncation_details_group_reasons_and_renderers_use_them() {
    let mut report = report_with(
        DiffNode::new(
            "root",
            DiffStatus::Different,
            DiffBody::Directory(DirectoryDiff {
                entries: vec![
                    DiffNode::new(
                        "data.csv",
                        DiffStatus::Different,
                        DiffBody::Table(table_diff(true, false)),
                    )
                    .with_completeness(ComparisonCompleteness::DetailTruncated),
                    text_node(
                        "notes.txt",
                        "text",
                        true,
                        ComparisonCompleteness::DetailTruncated,
                    ),
                ],
                total_entries: 2,
                truncated: false,
            }),
        ),
        DiffStatus::Different,
        ComparisonCompleteness::DetailTruncated,
    );
    report.root.completeness = ComparisonCompleteness::DetailTruncated;
    let details = detail_truncation_details(&report);
    assert!(
        details
            .iter()
            .any(|line| line == "table changed rows capped (--max-table-rows) [data.csv]"),
        "{details:?}"
    );
    assert!(
        details
            .iter()
            .any(|line| line == "text hunks capped (hunk limit) [notes.txt]"),
        "{details:?}"
    );

    let options = RenderOptions {
        color: false,
        summary_only: false,
        show_verdict: false,
        rich: false,
    };
    let ansi_text = ansi::render(&report, &options);
    let markdown_text = markdown::render(&report);
    let html_text = html::render(&report);
    let unified_text = unified::render(&report);
    for text in [&ansi_text, &markdown_text, &html_text] {
        assert!(text.contains("DETAIL TRUNCATED"), "{text}");
    }
    assert!(
        unified_text.contains("# detail truncated: all input was compared"),
        "{unified_text}"
    );
    for text in [&ansi_text, &markdown_text, &html_text, &unified_text] {
        assert!(text.contains("all input was compared"), "{text}");
        assert!(
            text.contains("table changed rows capped (--max-table-rows)"),
            "{text}"
        );
        assert!(text.contains("text hunks capped (hunk limit)"), "{text}");
        assert!(
            !text.contains("part of the input was skipped by limits"),
            "{text}"
        );
        assert!(text.contains("data.csv"), "{text}");
        assert!(text.contains("notes.txt"), "{text}");
    }
    assert!(
        ansi_text.contains("detail: table changed rows capped (--max-table-rows) [data.csv]"),
        "{ansi_text}"
    );
    assert!(
        unified_text.contains("# detail: table changed rows capped (--max-table-rows) [data.csv]"),
        "{unified_text}"
    );
    assert!(
        !markdown_text.contains("(truncated)"),
        "generic label should be replaced:\\n{markdown_text}"
    );
}

#[test]
fn input_truncation_notices_render_in_all_human_formats() {
    let mut report = report_with(
        DiffNode::new(
            "left",
            DiffStatus::Equal,
            DiffBody::Directory(DirectoryDiff {
                entries: Vec::new(),
                total_entries: 1,
                truncated: true,
            }),
        )
        .with_completeness(ComparisonCompleteness::Truncated),
        DiffStatus::Equal,
        ComparisonCompleteness::Truncated,
    );
    report.warnings = vec![
        "left: directory entry limit (1) reached; the scan stopped and the rest was not scanned"
            .to_string(),
    ];
    let options = RenderOptions {
        color: false,
        summary_only: false,
        show_verdict: false,
        rich: true,
    };
    let expected = "part of the input was skipped by limits: entry limit";
    let ansi_text = ansi::render(&report, &options);
    let markdown_text = markdown::render(&report);
    let html_text = html::render(&report);
    let unified_text = unified::render(&report);
    for text in [&ansi_text, &markdown_text, &html_text] {
        assert!(text.contains("TRUNCATED"), "{text}");
    }
    assert!(
        unified_text
            .contains("# input truncated: part of the input was skipped by limits: entry limit"),
        "{unified_text}"
    );
    for text in [&ansi_text, &markdown_text, &html_text] {
        assert!(text.contains("TRUNCATED"), "{text}");
        assert!(text.contains(expected), "{text}");
        assert!(text.contains("directory entry limit"), "{text}");
        assert!(
            text.contains("input truncated by limits; skipped input is not counted"),
            "{text}"
        );
    }
    assert!(unified_text.contains(expected), "{unified_text}");
    assert!(
        unified_text.contains("directory entry limit"),
        "{unified_text}"
    );
    assert!(
        unified::render_summary(&report)
            .contains("input truncated by limits; skipped input is not counted"),
        "{}",
        unified::render_summary(&report)
    );
}
