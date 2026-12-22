use diff_core::model::{DiffBody, DiffStatus};
use diff_core::{DiffEngine, DiffOptions};
use std::path::PathBuf;

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

#[test]
fn compares_extended_semantic_formats() {
    let cases = [
        ("extended/old.jsonl", "extended/new.jsonl", "jsonl"),
        (
            "extended/old.properties",
            "extended/new.properties",
            "properties",
        ),
        ("extended/old.env", "extended/new.env", "dotenv"),
        ("extended/old.srt", "extended/new.srt", "subtitle"),
        ("extended/old.vtt", "extended/new.vtt", "subtitle"),
        ("extended/old.ass", "extended/new.ass", "subtitle"),
        ("extended/old.md", "extended/new.md", "markdown"),
        ("extended/old.bson", "extended/new.bson", "bson"),
        ("extended/old.tf", "extended/new.tf", "hcl"),
        ("extended/old.mid", "extended/new.mid", "midi"),
        ("extended/old.npy", "extended/new.npy", "numpy"),
        (
            "extended/old.safetensors",
            "extended/new.safetensors",
            "safetensors",
        ),
        ("extended/old.gguf", "extended/new.gguf", "gguf"),
        ("extended/old.onnx", "extended/new.onnx", "onnx"),
        ("extended/old.pem", "extended/new.pem", "certificate"),
        ("extended/old.der", "extended/new.der", "certificate"),
    ];
    for (old, new, expected_format) in cases {
        let report = engine().compare(&fixture(old), &fixture(new)).unwrap();
        assert_eq!(
            report.status,
            DiffStatus::Different,
            "{old} vs {new}: warnings={:?}",
            report.warnings
        );
        assert!(
            report.warnings.is_empty(),
            "{old} vs {new} unexpectedly fell back: {:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, expected_format, "{old} vs {new}");
                assert!(!diff.changes.is_empty(), "{old} vs {new}");
            }
            other => panic!("expected structured diff for {old}/{new}, got {other:?}"),
        }

        let equal = engine().compare(&fixture(old), &fixture(old)).unwrap();
        assert_eq!(equal.status, DiffStatus::Equal, "{old} self compare");
    }
}

#[test]
fn compares_extended_compression_archive_and_cross_format_cases() {
    let lzma = engine()
        .compare(
            &fixture("extended/old.txt.lzma"),
            &fixture("extended/new.txt.lzma"),
        )
        .unwrap();
    assert_eq!(lzma.status, DiffStatus::Different);
    assert!(lzma.warnings.is_empty(), "{:?}", lzma.warnings);
    assert!(
        matches!(lzma.root.body, DiffBody::Text(_)),
        "{:?}",
        lzma.root.body
    );

    let lzma_equal = engine()
        .compare(
            &fixture("extended/old.txt.lzma"),
            &fixture("extended/old.txt.lzma"),
        )
        .unwrap();
    assert_eq!(lzma_equal.status, DiffStatus::Equal);

    let npz = engine()
        .compare(&fixture("extended/old.npz"), &fixture("extended/new.npz"))
        .unwrap();
    assert_eq!(npz.status, DiffStatus::Different);
    match &npz.root.body {
        DiffBody::Archive(diff) => {
            let array = diff
                .entries
                .iter()
                .find(|entry| entry.label == "array.npy")
                .expect("array.npy entry");
            assert_eq!(array.status, DiffStatus::Different);
            assert!(
                matches!(array.body, DiffBody::Structured(_)),
                "{:?}",
                array.body
            );
            let meta = diff
                .entries
                .iter()
                .find(|entry| entry.label == "meta.json")
                .expect("meta.json entry");
            assert_eq!(meta.status, DiffStatus::Equal);
        }
        other => panic!("expected NPZ archive diff, got {other:?}"),
    }

    let cert_cross = engine()
        .compare(&fixture("extended/old.pem"), &fixture("extended/old.der"))
        .unwrap();
    assert_eq!(
        cert_cross.status,
        DiffStatus::Equal,
        "{:?}",
        cert_cross.warnings
    );
    assert!(cert_cross.warnings.is_empty(), "{:?}", cert_cross.warnings);
}

#[test]
fn compares_snappy_framed_compressed_files() {
    use std::io::Write as _;

    let compress = |data: &[u8]| {
        let mut encoder = snap::write::FrameEncoder::new(Vec::new());
        encoder.write_all(data).unwrap();
        encoder.into_inner().unwrap()
    };
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.txt.sz");
    let new = dir.path().join("new.txt.sz");
    std::fs::write(&old, compress(b"alpha\nbeta\ngamma\n")).unwrap();
    std::fs::write(&new, compress(b"alpha\nbeta\ngamma changed\n")).unwrap();
    let report = engine().compare(&old, &new).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert!(matches!(report.root.body, DiffBody::Text(_)));
    let equal = engine().compare(&old, &old).unwrap();
    assert_eq!(equal.status, DiffStatus::Equal);
}

#[test]
fn compares_image_animation_metadata_even_when_first_frame_matches() {
    let report = engine()
        .compare(&fixture("extended/old.gif"), &fixture("extended/new.gif"))
        .unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    match &report.root.body {
        DiffBody::Image(diff) => {
            let frames = diff
                .metadata
                .iter()
                .find(|field| field.path == "metadata/frames")
                .expect("frame-count metadata change");
            assert_eq!(frames.left.as_deref(), Some("1"));
            assert_eq!(frames.right.as_deref(), Some("2"));
        }
        other => panic!("expected image diff, got {other:?}"),
    }
}

#[test]
fn ai_model_diffs_include_statistics_and_numeric_deltas() {
    let cases = [
        (
            "extended/old.npy",
            "extended/new.npy",
            "$.stats.mean",
            Some("$.data"),
        ),
        (
            "extended/old.safetensors",
            "extended/new.safetensors",
            "$.tensors.weight.stats.mean",
            Some("$.tensors.weight"),
        ),
        (
            "extended/old.gguf",
            "extended/new.gguf",
            "$.tensors[0].stats.mean",
            Some("$.tensors.weight"),
        ),
        (
            "extended/old.onnx",
            "extended/new.onnx",
            "$.graph.initializers[0].stats.mean",
            Some("$.graph.initializers.W"),
        ),
    ];
    for (old, new, stats_path, comparison_path) in cases {
        let report = engine().compare(&fixture(old), &fixture(new)).unwrap();
        assert_eq!(report.status, DiffStatus::Different, "{old}/{new}");
        let DiffBody::Structured(diff) = &report.root.body else {
            panic!("expected structured model diff for {old}/{new}");
        };
        assert!(
            diff.changes.iter().any(|change| change.path == stats_path),
            "missing {stats_path} for {old}/{new}: {:?}",
            diff.changes.iter().map(|c| &c.path).collect::<Vec<_>>()
        );
        if let Some(expected_path) = comparison_path {
            let comparison = diff
                .numeric_comparisons
                .iter()
                .find(|comparison| comparison.path == expected_path)
                .unwrap_or_else(|| {
                    panic!("missing numeric comparison {expected_path} for {old}/{new}")
                });
            assert_eq!(comparison.changed_values, 1, "{old}/{new}");
            assert_eq!(comparison.elements, 4, "{old}/{new}");
            assert!(
                (comparison.max_abs_delta - 0.5).abs() < 1e-5,
                "{old}/{new}: {}",
                comparison.max_abs_delta
            );
            assert!(
                (comparison.mean_abs_delta - 0.125).abs() < 1e-5,
                "{old}/{new}: {}",
                comparison.mean_abs_delta
            );
            assert!(comparison.cosine_similarity.unwrap() > 0.99, "{old}/{new}");
        }
    }
}

#[test]
fn extended_formats_work_in_lazy_mode() {
    let mut options = DiffOptions::default();
    options.lazy = true;
    options.jobs = 1;
    let lazy = DiffEngine::new(options);
    for (old, new) in [
        ("extended/old.jsonl", "extended/new.jsonl"),
        ("extended/old.md", "extended/new.md"),
        ("extended/old.npy", "extended/new.npy"),
        ("extended/old.gguf", "extended/new.gguf"),
        ("extended/old.onnx", "extended/new.onnx"),
        ("extended/old.pem", "extended/new.pem"),
    ] {
        let report = lazy.compare(&fixture(old), &fixture(new)).unwrap();
        assert_eq!(report.status, DiffStatus::Different, "{old}/{new}");
        assert!(
            report.warnings.is_empty(),
            "{old}/{new}: {:?}",
            report.warnings
        );
    }
}
