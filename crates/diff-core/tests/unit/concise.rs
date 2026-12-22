//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use crate::model::{
    ArchiveDiff, AudioDiff, DiffStatus, EqualInfo, FileKind, StructuredDiff, TextHunk, WaveformDiff,
};

fn text_node() -> DiffNode {
    DiffNode::new(
        "text",
        DiffStatus::Different,
        DiffBody::Text(TextDiff {
            format: "text".into(),
            encoding_left: "utf-8".into(),
            encoding_right: "utf-8".into(),
            left_lines: 2,
            right_lines: 2,
            left_final_newline: true,
            right_final_newline: true,
            byte_difference_ratio: 0.0,
            added_lines: 1,
            removed_lines: 1,
            hunks: vec![TextHunk {
                old_start: 1,
                old_len: 2,
                new_start: 1,
                new_len: 2,
                lines: vec![
                    TextLine {
                        tag: TextTag::Equal,
                        old_lineno: Some(1),
                        new_lineno: Some(1),
                        text: "same".into(),
                        ending: crate::model::LineEnding::Lf,
                        spans: Vec::new(),
                    },
                    TextLine {
                        tag: TextTag::Delete,
                        old_lineno: Some(2),
                        new_lineno: None,
                        text: "old".into(),
                        ending: crate::model::LineEnding::Lf,
                        spans: Vec::new(),
                    },
                    TextLine {
                        tag: TextTag::Insert,
                        old_lineno: None,
                        new_lineno: Some(2),
                        text: "new".into(),
                        ending: crate::model::LineEnding::Lf,
                        spans: Vec::new(),
                    },
                ],
            }],
            truncated: false,
        }),
    )
}

fn report(node: DiffNode) -> DiffReport {
    let mut report = DiffReport::new(
        crate::model::ArtifactInfo {
            path: "left".into(),
            kind: FileKind::Text,
            size: 0,
        },
        crate::model::ArtifactInfo {
            path: "right".into(),
            kind: FileKind::Text,
            size: 0,
        },
        DiffStatus::Different,
        Default::default(),
        node,
    );
    report.tool = "test";
    report.version = "0";
    report
}

#[test]
fn concise_text_drops_equal_context() {
    let mut report = report(text_node());
    apply(&mut report, 10);
    match &report.root.body {
        DiffBody::Text(diff) => {
            assert_eq!(diff.hunks[0].lines.len(), 2);
            assert!(
                diff.hunks[0]
                    .lines
                    .iter()
                    .all(|line| line.tag != TextTag::Equal)
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn custom_limit_caps_changed_lines() {
    let mut node = text_node();
    if let DiffBody::Text(diff) = &mut node.body {
        diff.hunks[0].lines = (0..12)
            .map(|index| TextLine {
                tag: TextTag::Insert,
                old_lineno: None,
                new_lineno: Some(index + 1),
                text: format!("line {index}"),
                ending: crate::model::LineEnding::Lf,
                spans: Vec::new(),
            })
            .collect();
    }
    let mut report = report(node);
    apply(&mut report, 5);
    match &report.root.body {
        DiffBody::Text(diff) => {
            assert!(diff.truncated);
            assert_eq!(diff.hunks[0].lines.len(), 5);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn custom_limit_caps_structured_numeric_comparisons() {
    let comparison = |index: usize| crate::model::NumericComparison {
        path: format!("$.tensors.t{index}"),
        dtype: "F32".into(),
        elements: 4,
        compared_elements: 4,
        sampled: false,
        changed_values: 1,
        max_abs_delta: 1.0,
        mean_abs_delta: 0.25,
        relative_l2: Some(0.1),
        cosine_similarity: Some(0.99),
    };
    let node = DiffNode::new(
        "model.safetensors",
        DiffStatus::Different,
        DiffBody::Structured(StructuredDiff {
            format: "safetensors".into(),
            changes: Vec::new(),
            truncated: false,
            difference_ratio: None,
            numeric_comparisons: vec![comparison(0), comparison(1), comparison(2)],
        }),
    );
    let mut report = report(node);
    apply(&mut report, 2);
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.numeric_comparisons.len(), 2);
            assert!(diff.truncated);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn audio_waveform_is_not_marked_truncated_without_dropped_changes() {
    let node = DiffNode::new(
        "audio",
        DiffStatus::Different,
        DiffBody::Audio(AudioDiff {
            left_format: "wav".into(),
            right_format: "wav".into(),
            left_duration_ms: 300,
            right_duration_ms: 300,
            left_bitrate: None,
            right_bitrate: None,
            left_sample_rate: Some(8_000),
            right_sample_rate: Some(8_000),
            left_channels: Some(1),
            right_channels: Some(1),
            tags: Vec::new(),
            content_differs: true,
            waveform: Some(WaveformDiff {
                sample_rate: 8_000,
                channels: 1,
                window_ms: 100,
                left: vec![0.0, 0.0, 0.0],
                right: vec![0.0, 0.0, 0.0],
                max_delta: 0.0,
                changed_windows: 0,
                truncated: false,
            }),
        }),
    );
    let mut report = report(node);
    apply(&mut report, 10);
    match &report.root.body {
        DiffBody::Audio(diff) => {
            let waveform = diff.waveform.as_ref().expect("waveform");
            assert!(waveform.left.is_empty());
            assert!(!waveform.truncated, "nothing was dropped");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn audio_waveform_marks_truncated_when_changes_are_dropped() {
    let node = DiffNode::new(
        "audio",
        DiffStatus::Different,
        DiffBody::Audio(AudioDiff {
            left_format: "wav".into(),
            right_format: "wav".into(),
            left_duration_ms: 400,
            right_duration_ms: 400,
            left_bitrate: None,
            right_bitrate: None,
            left_sample_rate: Some(8_000),
            right_sample_rate: Some(8_000),
            left_channels: Some(1),
            right_channels: Some(1),
            tags: Vec::new(),
            content_differs: true,
            waveform: Some(WaveformDiff {
                sample_rate: 8_000,
                channels: 1,
                window_ms: 100,
                left: vec![0.0, 0.5, 0.0, 0.5],
                right: vec![0.5, 0.0, 0.5, 0.0],
                max_delta: 0.5,
                changed_windows: 4,
                truncated: false,
            }),
        }),
    );
    let mut report = report(node);
    apply(&mut report, 2);
    match &report.root.body {
        DiffBody::Audio(diff) => {
            let waveform = diff.waveform.as_ref().expect("waveform");
            assert_eq!(waveform.left.len(), 2);
            assert!(waveform.truncated);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn concise_archive_drops_equal_entries() {
    let equal = DiffNode::new(
        "same.txt",
        DiffStatus::Equal,
        DiffBody::Equal(EqualInfo {
            kind: FileKind::Text,
            note: String::new(),
        }),
    );
    let changed = text_node();
    let mut report = report(DiffNode::new(
        "archive",
        DiffStatus::Different,
        DiffBody::Archive(ArchiveDiff {
            format: "zip".into(),
            entries: vec![equal, changed],
            total_entries: 2,
            truncated: false,
        }),
    ));
    apply(&mut report, 10);
    match &report.root.body {
        DiffBody::Archive(diff) => {
            assert_eq!(diff.entries.len(), 1);
            assert_eq!(diff.entries[0].label, "text");
            assert_eq!(diff.total_entries, 2);
        }
        other => panic!("{other:?}"),
    }
}
