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
