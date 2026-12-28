//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn plans_and_applies_left_to_right() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(left.join("sub")).unwrap();
    fs::create_dir_all(right.join("sub")).unwrap();
    fs::write(left.join("sub/a.txt"), "a").unwrap();
    fs::write(left.join("new.txt"), "new").unwrap();
    fs::write(right.join("old.txt"), "old").unwrap();
    fs::write(right.join("sub/a.txt"), "old a").unwrap();

    let plan = plan_sync(&left, &right, SyncMode::LeftToRight, &[], 1000).unwrap();
    assert_eq!(plan.actions.len(), 2);

    let stats = apply_sync(&plan, None).unwrap();
    assert_eq!(stats.copied, 2);
    assert_eq!(fs::read_to_string(right.join("sub/a.txt")).unwrap(), "a");
    assert!(right.join("old.txt").exists());
}

#[test]
fn mirror_deletes_extra_files_and_backs_up() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    let backup = dir.path().join("backup");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("keep.txt"), "same").unwrap();
    fs::write(right.join("keep.txt"), "same").unwrap();
    fs::write(right.join("extra.txt"), "extra").unwrap();

    let plan = plan_sync(&left, &right, SyncMode::MirrorLeftToRight, &[], 1000).unwrap();
    let stats = apply_sync(&plan, Some(&backup)).unwrap();
    assert_eq!(stats.deleted, 1);
    assert_eq!(stats.backed_up, 1);
    assert!(!right.join("extra.txt").exists());
    assert_eq!(
        fs::read_to_string(backup.join("extra.txt")).unwrap(),
        "extra"
    );
}

#[test]
fn excludes_are_respected() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("keep.txt"), "keep").unwrap();
    fs::write(left.join("skip.log"), "skip").unwrap();

    let plan = plan_sync(
        &left,
        &right,
        SyncMode::LeftToRight,
        &["*.log".to_string()],
        1000,
    )
    .unwrap();
    assert_eq!(plan.actions.len(), 1);
    assert_eq!(plan.actions[0].relative(), "keep.txt");
}

fn write_tree(root: &Path, relative: &str, contents: &[u8]) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

#[test]
fn sync_rejects_nested_directories() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = left.join("nested").join("right");
    fs::create_dir_all(&right).unwrap();
    write_tree(&left, "a.txt", b"a");
    write_tree(&right, "b.txt", b"b");

    let error = plan_sync(&left, &right, SyncMode::LeftToRight, &[], 1000).unwrap_err();
    assert!(error.to_string().contains("overlap"), "{error}");
    let error = plan_sync(&right, &left, SyncMode::MirrorRightToLeft, &[], 1000).unwrap_err();
    assert!(error.to_string().contains("overlap"), "{error}");
    assert!(!right.join("a.txt").exists());
    assert_eq!(fs::read(right.join("b.txt")).unwrap(), b"b");
}

#[test]
fn sync_rejects_overlapping_backup_directory_before_applying() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    write_tree(&left, "new.txt", b"new");
    write_tree(&right, "new.txt", b"old new");
    write_tree(&right, "old.txt", b"old");

    let plan = plan_sync(&left, &right, SyncMode::MirrorLeftToRight, &[], 1000).unwrap();
    for backup in [right.join("backup"), left.join("backup"), right.clone()] {
        let error = apply_sync(&plan, Some(&backup)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("backup directory must not overlap"),
            "{error}"
        );
        assert!(!backup.join("extra").exists());
        if backup != right {
            assert!(!backup.exists());
        }
        assert_eq!(fs::read(right.join("new.txt")).unwrap(), b"old new");
        assert_eq!(fs::read(right.join("old.txt")).unwrap(), b"old");
    }

    let backup = dir.path().join("backup");
    let stats = apply_sync(&plan, Some(&backup)).unwrap();
    assert_eq!(stats.copied, 1);
    assert_eq!(stats.deleted, 1);
    assert_eq!(stats.backed_up, 2);
    assert_eq!(fs::read(right.join("new.txt")).unwrap(), b"new");
    assert!(!right.join("old.txt").exists());
    assert_eq!(fs::read(backup.join("new.txt")).unwrap(), b"old new");
    assert_eq!(fs::read(backup.join("old.txt")).unwrap(), b"old");
}

#[test]
fn apply_sync_rejects_unsafe_plan_paths_before_mutating() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    write_tree(&left, "a.txt", b"source");
    write_tree(&right, "a.txt", b"destination");
    let plan = plan_sync(&left, &right, SyncMode::LeftToRight, &[], 1000).unwrap();
    let outside = dir.path().join("outside.txt");
    fs::write(&outside, b"outside").unwrap();
    let backup = dir.path().join("backup");

    let mut traversal = plan.clone();
    traversal.actions = vec![SyncAction::Copy {
        from: plan.left.join("a.txt"),
        to: outside.clone(),
        relative: "../outside.txt".to_string(),
    }];
    let error = apply_sync(&traversal, Some(&backup)).unwrap_err();
    assert!(
        error.to_string().contains("unsafe relative path"),
        "{error}"
    );
    assert_eq!(fs::read(&outside).unwrap(), b"outside");
    assert_eq!(fs::read(right.join("a.txt")).unwrap(), b"destination");
    assert!(!backup.exists());

    let mut escaping_target = plan.clone();
    escaping_target.actions = vec![SyncAction::Copy {
        from: plan.left.join("a.txt"),
        to: outside.clone(),
        relative: "a.txt".to_string(),
    }];
    let error = apply_sync(&escaping_target, None).unwrap_err();
    assert!(error.to_string().contains("escapes"), "{error}");
    assert_eq!(fs::read(&outside).unwrap(), b"outside");
}

fn create_file_symlink(original: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(original, link).is_ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (original, link);
        false
    }
}

fn create_dir_symlink(original: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(original, link).is_ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (original, link);
        false
    }
}

#[test]
fn sync_refuses_to_write_through_destination_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    let outside = dir.path().join("outside.txt");
    fs::write(&outside, b"outside").unwrap();
    write_tree(&left, "link.txt", b"new");
    if !create_file_symlink(&outside, &right.join("link.txt")) {
        return;
    }

    let error = plan_sync(&left, &right, SyncMode::LeftToRight, &[], 1000).unwrap_err();
    assert!(error.to_string().contains("symbolic link"), "{error}");
    assert_eq!(fs::read(&outside).unwrap(), b"outside");

    let outside_dir = dir.path().join("outside-dir");
    fs::create_dir_all(&outside_dir).unwrap();
    let left_dir = dir.path().join("left-dir");
    let right_dir = dir.path().join("right-dir");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    write_tree(&left_dir, "nested/file.txt", b"new");
    if create_dir_symlink(&outside_dir, &right_dir.join("nested")) {
        let error = plan_sync(&left_dir, &right_dir, SyncMode::LeftToRight, &[], 1000).unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");
        assert!(!outside_dir.join("file.txt").exists());
    }
}

#[test]
fn apply_sync_breaks_destination_hard_links_instead_of_overwriting_targets() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    let backup = dir.path().join("backup");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    write_tree(&left, "a.txt", b"new");
    let outside = dir.path().join("outside.txt");
    fs::write(&outside, b"victim").unwrap();
    if fs::hard_link(&outside, right.join("a.txt")).is_err() {
        return;
    }

    let plan = plan_sync(&left, &right, SyncMode::LeftToRight, &[], 1000).unwrap();
    apply_sync(&plan, Some(&backup)).unwrap();
    assert_eq!(fs::read(&outside).unwrap(), b"victim");
    assert_eq!(fs::read(right.join("a.txt")).unwrap(), b"new");
    assert_eq!(fs::read(backup.join("a.txt")).unwrap(), b"victim");
    assert_eq!(fs::read(&outside).unwrap(), b"victim");
}

#[cfg(unix)]
#[test]
fn sync_rejects_backslash_traversal_file_names() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    write_tree(&left, "..\\escape.txt", b"payload");
    let error = plan_sync(&left, &right, SyncMode::LeftToRight, &[], 1000).unwrap_err();
    assert!(error.to_string().contains("separator"), "{error}");
    assert!(!dir.path().join("escape.txt").exists());
}

#[test]
fn merge_text_keeps_conflict_markers_on_their_own_lines() {
    let result = crate::merge::merge_text(
        b"This is line 1.\nThis is line 2.",
        b"This is line 1.\nThis is line 2 changed.",
        b"This is line 1.\nThis is line 2 also changed.",
    );
    assert!(!result.clean);
    assert!(
        result
            .text
            .contains("This is line 2 changed.\n||||||| original\n"),
        "{}",
        result.text
    );
    assert!(
        result
            .text
            .contains("This is line 2 also changed.\n>>>>>>> theirs\n"),
        "{}",
        result.text
    );
    assert!(!result.text.contains(".|||||||"), "{}", result.text);
}

#[test]
fn merge_text_preserves_crlf_markers_and_clean_merges() {
    let conflict = crate::merge::merge_text(
        b"a\r\nb\r\nc\r\n",
        b"a\r\nLEFT\r\nc\r\n",
        b"a\r\nRIGHT\r\nc\r\n",
    );
    assert!(!conflict.clean);
    assert_eq!(
        conflict.text,
        "a\r\n<<<<<<< ours\r\nLEFT\r\n||||||| original\r\nb\r\n=======\r\nRIGHT\r\n>>>>>>> theirs\r\nc\r\n"
    );

    let clean =
        crate::merge::merge_text(b"a\r\nb\r\nc\r\n", b"A\r\nb\r\nc\r\n", b"a\r\nb\r\nC\r\n");
    assert!(clean.clean);
    assert_eq!(clean.text, "A\r\nb\r\nC\r\n");
}

#[test]
fn folder_merge_file_replacing_directory_is_clean() {
    use crate::folder_merge::merge_folders;

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let ours = dir.path().join("ours");
    let theirs = dir.path().join("theirs");
    let output = dir.path().join("merged");
    for root in [&base, &ours, &theirs] {
        fs::create_dir_all(root).unwrap();
    }
    write_tree(&base, "node/child.txt", b"base\n");
    write_tree(&ours, "node", b"replacement\n");
    write_tree(&theirs, "node", b"replacement\n");

    let result = merge_folders(&ours, &theirs, &base, &output, &[], 1000).unwrap();
    assert!(result.clean, "{:?}", result.conflicts);
    assert!(result.conflicts.is_empty());
    assert_eq!(fs::read(output.join("node")).unwrap(), b"replacement\n");
    assert!(!output.join("node/child.txt").exists());

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let ours = dir.path().join("ours");
    let theirs = dir.path().join("theirs");
    let output = dir.path().join("merged");
    for root in [&base, &ours, &theirs] {
        fs::create_dir_all(root).unwrap();
    }
    write_tree(&base, "node/child.txt", b"base\n");
    write_tree(&theirs, "node/child.txt", b"base\n");
    write_tree(&ours, "node", b"replacement\n");

    let result = merge_folders(&ours, &theirs, &base, &output, &[], 1000).unwrap();
    assert!(result.clean, "{:?}", result.conflicts);
    assert!(result.conflicts.is_empty());
    assert_eq!(fs::read(output.join("node")).unwrap(), b"replacement\n");
    assert!(!output.join("node/child.txt").exists());
}

#[test]
fn folder_merge_rejects_output_inside_source_without_creating_it() {
    use crate::folder_merge::merge_folders;

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let ours = dir.path().join("ours");
    let theirs = dir.path().join("theirs");
    for root in [&base, &ours, &theirs] {
        fs::create_dir_all(root).unwrap();
    }
    let output = ours.join("nested").join("merged");
    let error = merge_folders(&ours, &theirs, &base, &output, &[], 1000).unwrap_err();
    assert!(error.to_string().contains("must not be inside"), "{error}");
    assert!(!ours.join("nested").exists());
    assert!(!output.exists());
}

#[cfg(unix)]
#[test]
fn folder_merge_rejects_backslash_traversal_file_names() {
    use crate::folder_merge::merge_folders;

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let ours = dir.path().join("ours");
    let theirs = dir.path().join("theirs");
    let output = dir.path().join("merged");
    for root in [&base, &ours, &theirs] {
        fs::create_dir_all(root).unwrap();
    }
    write_tree(&ours, "..\\escape.txt", b"payload");
    let outside = dir.path().join("escape.txt");
    let error = merge_folders(&ours, &theirs, &base, &output, &[], 1000).unwrap_err();
    assert!(error.to_string().contains("separator"), "{error}");
    assert!(!outside.exists());
}

#[test]
fn folder_merge_conflict_markers_match_crlf_content() {
    use crate::folder_merge::merge_folders;

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let ours = dir.path().join("ours");
    let theirs = dir.path().join("theirs");
    let output = dir.path().join("merged");
    for root in [&base, &ours, &theirs] {
        fs::create_dir_all(root).unwrap();
    }
    write_tree(&base, "a.txt", b"base\r\n");
    write_tree(&ours, "a.txt", b"ours\r\n");
    write_tree(&theirs, "a.txt", b"theirs\r\n");

    let result = merge_folders(&ours, &theirs, &base, &output, &[], 1000).unwrap();
    assert!(!result.clean);
    let bytes = fs::read(output.join("a.txt")).unwrap();
    assert_eq!(
        bytes,
        b"<<<<<<< ours\r\nours\r\n=======\r\ntheirs\r\n>>>>>>> theirs\r\n"
    );
}
