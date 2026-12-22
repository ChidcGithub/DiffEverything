use diff_core::model::{DiffBody, DiffStatus};
use diff_core::{DiffEngine, DiffOptions};
use std::path::PathBuf;

#[path = "../support/pdb_builder.rs"]
mod builder;

use builder::{sample_msf2, sample_pdb};

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn write_pair(dir: &std::path::Path, old: &[u8], new: &[u8]) -> (PathBuf, PathBuf) {
    let left = dir.join("old.pdb");
    let right = dir.join("new.pdb");
    std::fs::write(&left, old).expect("write old pdb");
    std::fs::write(&right, new).expect("write new pdb");
    (left, right)
}

#[test]
fn compares_pdb_msf_semantically_and_handles_equality() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (left, right) = write_pair(dir.path(), &sample_pdb(0), &sample_pdb(1));
    let report = engine().compare(&left, &right).expect("pdb diff");
    assert_eq!(report.status, DiffStatus::Different);
    assert!(
        report.warnings.is_empty(),
        "unexpected warnings: {:?}",
        report.warnings
    );
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "pdb");
            let paths: Vec<&str> = diff.changes.iter().map(|c| c.path.as_str()).collect();
            for expected in [
                "$.pdb_info.age",
                "$.pdb_info.guid",
                "$.dbi.modules.items[0].module",
                "$.tpi.records_sha256",
                "$.names.strings[0]",
            ] {
                assert!(paths.contains(&expected), "missing {expected}: {paths:?}");
            }
        }
        other => panic!("expected structured PDB diff, got {other:?}"),
    }

    let equal = engine().compare(&left, &left).expect("equal pdb diff");
    assert_eq!(equal.status, DiffStatus::Equal);

    let msf2_dir = tempfile::tempdir().expect("tempdir");
    let left2 = msf2_dir.path().join("old2.pdb");
    let right2 = msf2_dir.path().join("new2.pdb");
    std::fs::write(&left2, sample_msf2(0)).expect("write old msf2");
    std::fs::write(&right2, sample_msf2(1)).expect("write new msf2");
    let report2 = engine().compare(&left2, &right2).expect("msf2 diff");
    assert_eq!(report2.status, DiffStatus::Different);
    assert!(report2.warnings.is_empty(), "{:?}", report2.warnings);
    match &report2.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "pdb");
            assert!(
                diff.changes
                    .iter()
                    .any(|change| change.path == "$.container.streams[1].sha256"),
                "{:?}",
                diff.changes
                    .iter()
                    .map(|change| &change.path)
                    .collect::<Vec<_>>()
            );
        }
        other => panic!("expected structured MSF2 diff, got {other:?}"),
    }
}

#[test]
fn malformed_pdb_falls_back_to_binary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let left = dir.path().join("broken-left.pdb");
    let right = dir.path().join("broken-right.pdb");
    std::fs::write(&left, b"not a valid pdb").expect("write left");
    std::fs::write(&right, b"another invalid pdb").expect("write right");
    let report = engine().compare(&left, &right).expect("malformed pdb diff");
    assert_eq!(report.status, DiffStatus::Different);
    assert!(
        matches!(report.root.body, DiffBody::Binary(_)),
        "expected binary fallback, got {:?}",
        report.root.body
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary")),
        "warnings: {:?}",
        report.warnings
    );

    // A valid PDB on one side and a truncated PDB on the other also falls
    // back to binary comparison.
    let valid = dir.path().join("valid.pdb");
    let truncated = dir.path().join("truncated.pdb");
    let bytes = sample_pdb(0);
    std::fs::write(&valid, &bytes).expect("write valid");
    std::fs::write(&truncated, &bytes[..bytes.len() - 128]).expect("write truncated");
    let report = engine()
        .compare(&valid, &truncated)
        .expect("partial pdb diff");
    assert!(matches!(report.root.body, DiffBody::Binary(_)));
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary"))
    );
}

#[test]
fn pdb_formats_work_in_lazy_mode() {
    let mut options = DiffOptions::default();
    options.lazy = true;
    options.jobs = 1;
    let lazy = DiffEngine::new(options);
    let dir = tempfile::tempdir().expect("tempdir");
    let (left, right) = write_pair(dir.path(), &sample_pdb(0), &sample_pdb(1));
    let report = lazy.compare(&left, &right).expect("lazy pdb diff");
    assert_eq!(report.status, DiffStatus::Different);
    assert!(
        report.warnings.is_empty(),
        "unexpected warnings: {:?}",
        report.warnings
    );
    match &report.root.body {
        DiffBody::Structured(diff) => assert_eq!(diff.format, "pdb"),
        other => panic!("expected structured PDB diff in lazy mode, got {other:?}"),
    }
}
