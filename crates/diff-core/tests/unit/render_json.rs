//! Contract tests for the serialized report envelope.

use super::*;
use crate::model::{
    ArtifactInfo, DiffBody, DiffNode, DiffReport, DiffStatus, EqualInfo, FileKind, OneSidedInfo,
    PresenceSide, REPORT_SCHEMA_VERSION, Summary,
};

fn equal_report() -> DiffReport {
    DiffReport::new(
        ArtifactInfo {
            path: "left.txt".into(),
            kind: FileKind::Text,
            size: 3,
        },
        ArtifactInfo {
            path: "right.txt".into(),
            kind: FileKind::Text,
            size: 3,
        },
        DiffStatus::Equal,
        Summary {
            files_compared: 1,
            files_equal: 1,
            ..Summary::default()
        },
        DiffNode::new(
            "",
            DiffStatus::Equal,
            DiffBody::Equal(EqualInfo {
                kind: FileKind::Text,
                note: "identical".into(),
            }),
        ),
    )
}

#[test]
fn report_json_carries_the_schema_version_and_verdict() {
    let report = equal_report();
    let text = render(&report);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["schema_version"], REPORT_SCHEMA_VERSION);
    assert_eq!(value["tool"], "DiffEverything");
    assert_eq!(value["status"], "equal");
    assert_eq!(value["verdict"], "identical");
    assert_eq!(value["root"]["body"]["type"], "equal");

    // The top-level envelope is part of the 2.0 contract. Adding a key is a
    // schema change and must update this list, REPORT_SCHEMA_VERSION, and the
    // JSON schema documentation.
    let keys = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            "completely_different",
            "completeness",
            "difference_ratio",
            "elapsed_ms",
            "expanded_bytes",
            "left",
            "right",
            "root",
            "schema_version",
            "status",
            "summary",
            "tool",
            "verdict",
            "version",
            "warnings",
        ]
    );
}

#[test]
fn json_schema_matches_the_rendered_envelope() {
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../../../../docs/diff-report-v2.schema.json")).unwrap();
    assert_eq!(
        schema["properties"]["schema_version"]["const"],
        REPORT_SCHEMA_VERSION
    );
    let report = equal_report();
    let value: serde_json::Value = serde_json::from_str(&render(&report)).unwrap();
    for key in schema["required"].as_array().unwrap() {
        let key = key.as_str().unwrap();
        assert!(value.get(key).is_some(), "missing required key {key}");
    }
}

#[test]
fn summary_json_keeps_the_schema_version_and_changed_paths() {
    let mut report = equal_report();
    report.status = DiffStatus::Different;
    report.root = DiffNode::new(
        "left.txt",
        DiffStatus::Different,
        DiffBody::OneSided(OneSidedInfo {
            side: PresenceSide::LeftOnly,
            kind: FileKind::Text,
            size: 0,
        }),
    )
    .with_renamed_from("old.txt");
    let text = render_summary(&report);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["schema_version"], REPORT_SCHEMA_VERSION);
    assert_eq!(value["verdict"], "different");
    assert_eq!(value["changed_paths"][0]["marker"], "-");
    assert_eq!(
        value["changed_paths"][0]["path"],
        "left.txt (renamed from old.txt)"
    );
}
