//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn existing_output_content_is_never_deleted() {
    let root = tempfile::tempdir().unwrap();
    let sentinel = root.path().join("keep.txt");
    std::fs::write(&sentinel, b"keep").unwrap();
    let selected = prepare_visual_output_dir(root.path()).unwrap();
    assert_ne!(selected, root.path());
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
    assert!(selected.is_dir());

    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        prepare_visual_output_dir(empty.path()).unwrap(),
        empty.path()
    );
}

#[test]
fn page_numbers_are_sorted() {
    assert_eq!(page_number(Path::new("page-1.png")), Some(1));
    assert_eq!(page_number(Path::new("page-12.png")), Some(12));
    assert_eq!(page_number(Path::new("page.png")), None);
}
