//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn accepts_plain_relative_paths() {
    assert!(safe_relative_path("file.txt"));
    assert!(safe_relative_path("dir/file.txt"));
    assert!(safe_relative_path("dir with spaces/file-name.txt"));
    assert!(safe_relative_path("a/b:c"));
}

#[test]
fn rejects_traversal_and_absolute_paths() {
    assert!(!safe_relative_path(""));
    assert!(!safe_relative_path("."));
    assert!(!safe_relative_path(".."));
    assert!(!safe_relative_path("../evil.txt"));
    assert!(!safe_relative_path("dir/../../evil.txt"));
    assert!(!safe_relative_path("dir/./file.txt"));
    assert!(!safe_relative_path("dir//file.txt"));
    assert!(!safe_relative_path("/etc/passwd"));
    assert!(!safe_relative_path("//server/share/file.txt"));
    assert!(!safe_relative_path("dir\\file.txt"));
}

#[test]
fn rejects_windows_drive_paths() {
    // These are absolute or drive-relative on Windows; `Path::join` would
    // otherwise write outside the output directory.
    assert!(!safe_relative_path("C:/Windows/System32/evil.txt"));
    assert!(!safe_relative_path("C:evil.txt"));
    assert!(!safe_relative_path("c:/evil.txt"));
}

#[test]
fn rejects_windows_device_names_and_alias_components() {
    assert!(!safe_relative_path("CON"));
    assert!(!safe_relative_path("dir/NUL.txt"));
    assert!(!safe_relative_path("aux/file"));
    assert!(!safe_relative_path("COM1"));
    assert!(!safe_relative_path("dir/LPT9.log"));
    assert!(!safe_relative_path("CONIN$"));
    assert!(!safe_relative_path("dir./file.txt"));
    assert!(!safe_relative_path("dir/file "));
    assert!(!safe_relative_path("dir/\0file"));
    assert!(safe_relative_path("console/file.txt"));
    assert!(safe_relative_path("dir/COM10.txt"));
}

fn write_manifest_patch(
    path: &Path,
    operations: Vec<FolderPatchOperation>,
    entries: &[(&str, &[u8])],
) {
    let manifest = FolderPatchManifest {
        format: PATCH_FORMAT.to_string(),
        version: PATCH_VERSION,
        operations,
    };
    let file = fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    writer.start_file("manifest.json", options).unwrap();
    writer
        .write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    for (name, data) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap();
}

#[test]
fn folder_patch_rejects_conflicting_or_unsafe_operations_without_output() {
    let workspace = tempfile::tempdir().unwrap();
    let source = workspace.path().join("source");
    let patch_path = workspace.path().join("malicious.patch");
    fs::create_dir_all(source.join("dir")).unwrap();
    fs::write(source.join("dir/existing.txt"), b"base").unwrap();

    let cases: Vec<(Vec<FolderPatchOperation>, &str)> = vec![
        (
            vec![
                FolderPatchOperation::Add {
                    path: "a".to_string(),
                    entry: "files/0.bin".to_string(),
                },
                FolderPatchOperation::Add {
                    path: "a/b".to_string(),
                    entry: "files/1.bin".to_string(),
                },
            ],
            "conflicts",
        ),
        (
            vec![
                FolderPatchOperation::Add {
                    path: "dup.txt".to_string(),
                    entry: "files/0.bin".to_string(),
                },
                FolderPatchOperation::Add {
                    path: "dup.txt".to_string(),
                    entry: "files/0.bin".to_string(),
                },
            ],
            "duplicate path",
        ),
        (
            vec![FolderPatchOperation::Add {
                path: "../evil.txt".to_string(),
                entry: "files/0.bin".to_string(),
            }],
            "unsafe add operation",
        ),
        (
            vec![FolderPatchOperation::Modify {
                path: "missing.txt".to_string(),
                entry: "files/0.bin".to_string(),
                source_size: 4,
                source_hash: 0,
            }],
            "missing or not a regular file",
        ),
        (
            vec![FolderPatchOperation::Add {
                path: "dir/existing.txt".to_string(),
                entry: "files/0.bin".to_string(),
            }],
            "already exists",
        ),
    ];

    for (index, (operations, expected)) in cases.into_iter().enumerate() {
        write_manifest_patch(&patch_path, operations, &[("files/0.bin", b"data")]);
        let output = workspace.path().join(format!("out-{index}"));
        let error = apply_folder_patch(&source, &patch_path, &output, 1000).unwrap_err();
        assert!(error.to_string().contains(expected), "{index}: {error}");
        assert!(!output.exists(), "{index}");
    }
}

#[test]
fn folder_patch_cleans_up_failed_staging_and_empty_outputs() {
    let workspace = tempfile::tempdir().unwrap();
    let source = workspace.path().join("source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("keep.txt"), b"keep").unwrap();
    let patch_path = workspace.path().join("broken.patch");
    write_manifest_patch(
        &patch_path,
        vec![FolderPatchOperation::Add {
            path: "ok.txt".to_string(),
            entry: "files/missing.bin".to_string(),
        }],
        &[],
    );

    let output = workspace.path().join("out-new");
    assert!(apply_folder_patch(&source, &patch_path, &output, 1000).is_err());
    assert!(!output.exists());

    let existing_output = workspace.path().join("out-existing");
    fs::create_dir_all(&existing_output).unwrap();
    assert!(apply_folder_patch(&source, &patch_path, &existing_output, 1000).is_err());
    assert!(existing_output.is_dir());
    assert!(fs::read_dir(&existing_output).unwrap().next().is_none());
    assert!(!existing_output.join("ok.txt").exists());

    let nested_output = source.join("nested-out");
    let error = apply_folder_patch(&source, &patch_path, &nested_output, 1000).unwrap_err();
    assert!(
        error.to_string().contains("inside the source directory"),
        "{error}"
    );
    assert!(!nested_output.exists());
}

#[test]
fn folder_patch_roundtrips_file_directory_replacements() {
    let workspace = tempfile::tempdir().unwrap();
    for (name, left_file, right_file) in [
        ("dir-to-file", "node/child.txt", "node"),
        ("file-to-dir", "node", "node/child.txt"),
    ] {
        let left = workspace.path().join(format!("{name}-left"));
        let right = workspace.path().join(format!("{name}-right"));
        let output = workspace.path().join(format!("{name}-out"));
        let patch = workspace.path().join(format!("{name}.patch"));
        for (root, relative, data) in [
            (&left, left_file, &b"left"[..]),
            (&right, right_file, &b"right"[..]),
        ] {
            let path = root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        create_folder_patch(&left, &right, &patch, &[], 1000).unwrap();
        apply_folder_patch(&left, &patch, &output, 1000).unwrap();
        assert_eq!(
            fs::read(output.join(right_file)).unwrap(),
            b"right",
            "{name}"
        );
        if right_file == "node" {
            assert!(output.join("node").is_file(), "{name}");
            assert!(!output.join("node/child.txt").exists(), "{name}");
        } else {
            assert_eq!(
                fs::read(output.join("node/child.txt")).unwrap(),
                b"right",
                "{name}"
            );
        }
    }
}
