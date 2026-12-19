//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

fn write_notebook(dir: &std::path::Path, name: &str, cells: Vec<Value>) -> Vec<u8> {
    let value = notebook_json(cells);
    write_notebook_value(dir, name, &value)
}

fn write_notebook_value(dir: &std::path::Path, name: &str, value: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec_pretty(value).unwrap();
    std::fs::write(dir.join(name), &bytes).unwrap();
    bytes
}

fn set_field(value: &mut Value, key: &str, field_value: Value) {
    value
        .as_object_mut()
        .unwrap()
        .insert(key.to_string(), field_value);
}

#[test]
fn compares_cells_by_id() {
    let dir = tempfile::tempdir().unwrap();
    let left = write_notebook(
        dir.path(),
        "left.ipynb",
        vec![
            notebook_cell("a", "markdown", "# Old\n"),
            notebook_cell("b", "code", "value = 1\n"),
        ],
    );
    let right = write_notebook(
        dir.path(),
        "right.ipynb",
        vec![
            notebook_cell("a", "markdown", "# New\n"),
            notebook_cell("b", "code", "value = 1\n"),
            notebook_cell("c", "code", "added = True\n"),
        ],
    );
    let diff = compare_notebooks(&left, &right, 100).unwrap();
    assert_eq!(diff.left_cells, 2);
    assert_eq!(diff.right_cells, 3);
    assert_eq!(diff.cells_added, 1);
    assert_eq!(diff.cells_removed, 0);
    assert_eq!(diff.changed_cells.len(), 1);
    assert_eq!(diff.changed_cells[0].cell_type, "markdown");
    assert!(diff.changed_cells[0].source.is_some());
}

#[test]
fn reports_execution_count_changes_without_cell_ids() {
    let dir = tempfile::tempdir().unwrap();
    let left = write_notebook(
        dir.path(),
        "left.ipynb",
        vec![json!({
            "cell_type": "code",
            "source": "value = 1\n",
            "outputs": [],
            "execution_count": 1,
            "metadata": {}
        })],
    );
    let right = write_notebook(
        dir.path(),
        "right.ipynb",
        vec![json!({
            "cell_type": "code",
            "source": "value = 1\n",
            "outputs": [],
            "execution_count": 2,
            "metadata": {}
        })],
    );
    let diff = compare_notebooks(&left, &right, 100).unwrap();
    assert_eq!(diff.changed_cells.len(), 1, "{diff:?}");
    assert!(diff.changed_cells[0].execution_changed);
}

#[test]
fn reports_moved_cells() {
    let dir = tempfile::tempdir().unwrap();
    let left = write_notebook(
        dir.path(),
        "left.ipynb",
        vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b\n"),
            notebook_cell("c", "markdown", "c\n"),
        ],
    );
    let right = write_notebook(
        dir.path(),
        "right.ipynb",
        vec![
            notebook_cell("c", "markdown", "c\n"),
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b\n"),
        ],
    );
    let diff = compare_notebooks(&left, &right, 100).unwrap();
    assert!(diff.cells_moved > 0);
    assert_eq!(diff.cells_added, 0);
    assert_eq!(diff.cells_removed, 0);
    assert!(diff.changed_cells.is_empty());
}

#[test]
fn changed_cell_can_move_without_being_added_or_removed() {
    let dir = tempfile::tempdir().unwrap();
    let left = write_notebook(
        dir.path(),
        "left.ipynb",
        vec![
            notebook_cell("a", "code", "value = 1\n"),
            notebook_cell("b", "code", "other = 2\n"),
        ],
    );
    let right = write_notebook(
        dir.path(),
        "right.ipynb",
        vec![
            notebook_cell("b", "code", "other = 2\n"),
            notebook_cell("a", "code", "value = 10\n"),
        ],
    );
    let diff = compare_notebooks(&left, &right, 100).unwrap();
    assert_eq!(diff.cells_added, 0);
    assert_eq!(diff.cells_removed, 0);
    assert_eq!(diff.cells_moved, 1);
    assert_eq!(diff.changed_cells.len(), 1);
    assert_eq!(diff.changed_cells[0].index, 2);
}

#[test]
fn detects_moves_for_cells_without_ids() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = notebook_cell("a", "markdown", "first\n");
    first.as_object_mut().unwrap().remove("id");
    let mut second = notebook_cell("b", "markdown", "second\n");
    second.as_object_mut().unwrap().remove("id");
    let left = write_notebook(
        dir.path(),
        "left.ipynb",
        vec![first.clone(), second.clone()],
    );
    let right = write_notebook(dir.path(), "right.ipynb", vec![second, first]);
    let diff = compare_notebooks(&left, &right, 100).unwrap();
    assert_eq!(diff.cells_moved, 1);
    assert_eq!(diff.cells_added, 1);
    assert_eq!(diff.cells_removed, 1);
}

#[test]
fn merge_preserves_ours_cell_order() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_notebook(
        dir.path(),
        "base.ipynb",
        vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b\n"),
        ],
    );
    let ours = write_notebook(
        dir.path(),
        "ours.ipynb",
        vec![
            notebook_cell("b", "markdown", "b\n"),
            notebook_cell("a", "markdown", "a\n"),
        ],
    );
    let theirs = write_notebook(
        dir.path(),
        "theirs.ipynb",
        vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b changed\n"),
        ],
    );
    let merged = merge_notebooks(&base, &ours, &theirs).unwrap();
    assert!(merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    let cells = value["cells"].as_array().unwrap();
    assert_eq!(cells[0]["id"], "b");
    assert!(cells[0]["source"].to_string().contains("b changed"));
    assert_eq!(cells[1]["id"], "a");
}

#[test]
fn honors_one_sided_cell_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_notebook(
        dir.path(),
        "base.ipynb",
        vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b\n"),
        ],
    );
    let ours = write_notebook(
        dir.path(),
        "ours.ipynb",
        vec![notebook_cell("a", "markdown", "a\n")],
    );
    let theirs = write_notebook(
        dir.path(),
        "theirs.ipynb",
        vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b\n"),
        ],
    );
    let merged = merge_notebooks(&base, &ours, &theirs).unwrap();
    assert!(merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    assert_eq!(value["cells"].as_array().unwrap().len(), 1);
}

#[test]
fn delete_versus_edit_is_a_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_notebook(
        dir.path(),
        "base.ipynb",
        vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b\n"),
        ],
    );
    let ours = write_notebook(
        dir.path(),
        "ours.ipynb",
        vec![notebook_cell("a", "markdown", "a\n")],
    );
    let theirs = write_notebook(
        dir.path(),
        "theirs.ipynb",
        vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b changed\n"),
        ],
    );
    let merged = merge_notebooks(&base, &ours, &theirs).unwrap();
    assert!(!merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    let cells = value["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 2);
    assert!(cells[1]["source"].to_string().contains("b changed"));
}

#[test]
fn merges_non_conflicting_cells() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_notebook(
        dir.path(),
        "base.ipynb",
        vec![
            notebook_cell("a", "markdown", "# Base\n"),
            notebook_cell("b", "code", "x = 1\n"),
        ],
    );
    let ours = write_notebook(
        dir.path(),
        "ours.ipynb",
        vec![
            notebook_cell("a", "markdown", "# Ours\n"),
            notebook_cell("b", "code", "x = 1\n"),
        ],
    );
    let theirs = write_notebook(
        dir.path(),
        "theirs.ipynb",
        vec![
            notebook_cell("a", "markdown", "# Base\n"),
            notebook_cell("b", "code", "x = 2\n"),
        ],
    );
    let merged = merge_notebooks(&base, &ours, &theirs).unwrap();
    assert!(merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    let cells = value["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 2);
    assert!(cells[0]["source"].to_string().contains("Ours"));
    assert!(cells[1]["source"].to_string().contains("x = 2"));
}

#[test]
fn detects_cell_metadata_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut left_cell = notebook_cell("a", "markdown", "text\n");
    set_field(
        &mut left_cell,
        "metadata",
        json!({"tags": ["draft"], "collapsed": false}),
    );
    let mut right_cell = notebook_cell("a", "markdown", "text\n");
    set_field(
        &mut right_cell,
        "metadata",
        json!({"tags": ["final"], "collapsed": true}),
    );
    let left = write_notebook(dir.path(), "left.ipynb", vec![left_cell]);
    let right = write_notebook(dir.path(), "right.ipynb", vec![right_cell]);
    let diff = compare_notebooks(&left, &right, 100).unwrap();
    assert_eq!(diff.changed_cells.len(), 1, "{diff:?}");
    assert!(diff.changed_cells[0].source.is_none());
    assert!(!diff.changed_cells[0].outputs_changed);
    assert!(!diff.changed_cells[0].execution_changed);
}

#[test]
fn detects_cell_metadata_changes_without_ids() {
    let dir = tempfile::tempdir().unwrap();
    let mut left_cell = notebook_cell("a", "markdown", "text\n");
    left_cell.as_object_mut().unwrap().remove("id");
    set_field(&mut left_cell, "metadata", json!({"tags": ["draft"]}));
    let mut right_cell = notebook_cell("b", "markdown", "text\n");
    right_cell.as_object_mut().unwrap().remove("id");
    set_field(&mut right_cell, "metadata", json!({"tags": ["final"]}));
    let left = write_notebook(dir.path(), "left.ipynb", vec![left_cell]);
    let right = write_notebook(dir.path(), "right.ipynb", vec![right_cell]);
    let diff = compare_notebooks(&left, &right, 100).unwrap();
    assert_eq!(diff.changed_cells.len(), 1, "{diff:?}");
    assert_eq!(diff.cells_added, 0);
    assert_eq!(diff.cells_removed, 0);
}

#[test]
fn detects_attachment_and_output_metadata_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut left_markdown = notebook_cell("a", "markdown", "![plot](attachment:plot.png)\n");
    set_field(
        &mut left_markdown,
        "attachments",
        json!({"plot.png": {"image/png": "AAAA"}}),
    );
    let mut right_markdown = notebook_cell("a", "markdown", "![plot](attachment:plot.png)\n");
    set_field(
        &mut right_markdown,
        "attachments",
        json!({"plot.png": {"image/png": "BBBB"}}),
    );
    let mut left_code = notebook_cell("b", "code", "display(x)\n");
    set_field(
        &mut left_code,
        "outputs",
        json!([{
            "output_type": "display_data",
            "data": {"text/plain": "x"},
            "metadata": {"source": "cell-a"}
        }]),
    );
    let mut right_code = notebook_cell("b", "code", "display(x)\n");
    set_field(
        &mut right_code,
        "outputs",
        json!([{
            "output_type": "display_data",
            "data": {"text/plain": "x"},
            "metadata": {"source": "cell-b"}
        }]),
    );
    let left = write_notebook(dir.path(), "left.ipynb", vec![left_markdown, left_code]);
    let right = write_notebook(dir.path(), "right.ipynb", vec![right_markdown, right_code]);
    let diff = compare_notebooks(&left, &right, 100).unwrap();
    assert_eq!(diff.changed_cells.len(), 2, "{diff:?}");
    let markdown = diff
        .changed_cells
        .iter()
        .find(|cell| cell.cell_type == "markdown")
        .unwrap();
    assert!(markdown.source.is_none());
    let code = diff
        .changed_cells
        .iter()
        .find(|cell| cell.cell_type == "code")
        .unwrap();
    assert!(code.outputs_changed);
}

#[test]
fn merge_combines_cell_metadata_and_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let mut base_cell = notebook_cell("a", "markdown", "text\n");
    set_field(
        &mut base_cell,
        "metadata",
        json!({"tags": ["draft"], "collapsed": false}),
    );
    let mut ours_cell = base_cell.clone();
    set_field(
        &mut ours_cell,
        "metadata",
        json!({"tags": ["final"], "collapsed": false}),
    );
    let mut theirs_cell = base_cell.clone();
    set_field(
        &mut theirs_cell,
        "metadata",
        json!({"tags": ["draft"], "collapsed": true}),
    );
    set_field(
        &mut theirs_cell,
        "attachments",
        json!({"plot.png": {"image/png": "AAAA"}}),
    );
    let base = write_notebook(dir.path(), "base.ipynb", vec![base_cell]);
    let ours = write_notebook(dir.path(), "ours.ipynb", vec![ours_cell]);
    let theirs = write_notebook(dir.path(), "theirs.ipynb", vec![theirs_cell]);

    let merged = merge_notebooks(&base, &ours, &theirs).unwrap();
    assert!(merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    let cell = &value["cells"][0];
    assert_eq!(cell["metadata"]["tags"], json!(["final"]));
    assert_eq!(cell["metadata"]["collapsed"], json!(true));
    assert_eq!(cell["attachments"]["plot.png"]["image/png"], json!("AAAA"));
}

#[test]
fn merge_combines_root_metadata_and_reports_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let make_notebook = |kernelspec_name: &str, python_version: &str| {
        let mut value = notebook_json(vec![notebook_cell("a", "markdown", "a\n")]);
        value["metadata"] = json!({
            "kernelspec": {"display_name": kernelspec_name, "name": "python3"},
            "language_info": {"name": "python", "version": python_version}
        });
        value
    };
    let base = write_notebook_value(dir.path(), "base.ipynb", &make_notebook("Python 3", "3.11"));
    let ours = write_notebook_value(
        dir.path(),
        "ours.ipynb",
        &make_notebook("Python 3.11", "3.11"),
    );
    let theirs = write_notebook_value(
        dir.path(),
        "theirs.ipynb",
        &make_notebook("Python 3", "3.12"),
    );
    let merged = merge_notebooks(&base, &ours, &theirs).unwrap();
    assert!(merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    assert_eq!(
        value["metadata"]["kernelspec"]["display_name"],
        json!("Python 3.11")
    );
    assert_eq!(value["metadata"]["language_info"]["version"], json!("3.12"));

    let conflict_ours = write_notebook_value(
        dir.path(),
        "conflict_ours.ipynb",
        &make_notebook("Python 3.11", "3.11"),
    );
    let conflict_theirs = write_notebook_value(
        dir.path(),
        "conflict_theirs.ipynb",
        &make_notebook("Python 3.12", "3.11"),
    );
    let conflicted = merge_notebooks(&base, &conflict_ours, &conflict_theirs).unwrap();
    assert!(!conflicted.clean);
    let value: Value = serde_json::from_str(&conflicted.text).unwrap();
    assert_eq!(
        value["metadata"]["kernelspec"]["display_name"],
        json!("Python 3.11")
    );
}

#[test]
fn merge_reports_cell_type_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_notebook(
        dir.path(),
        "base.ipynb",
        vec![notebook_cell("a", "markdown", "text\n")],
    );
    let ours = write_notebook(
        dir.path(),
        "ours.ipynb",
        vec![notebook_cell("a", "code", "text\n")],
    );
    let theirs = write_notebook(
        dir.path(),
        "theirs.ipynb",
        vec![notebook_cell("a", "raw", "text\n")],
    );
    let merged = merge_notebooks(&base, &ours, &theirs).unwrap();
    assert!(!merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    assert_eq!(value["cells"][0]["cell_type"], json!("code"));
}

#[test]
fn merge_keeps_inserted_cells_in_position() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_notebook(
        dir.path(),
        "base.ipynb",
        vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b\n"),
        ],
    );
    let ours = write_notebook(
        dir.path(),
        "ours.ipynb",
        vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("x", "markdown", "x\n"),
            notebook_cell("b", "markdown", "b\n"),
        ],
    );
    let theirs = write_notebook(
        dir.path(),
        "theirs.ipynb",
        vec![
            notebook_cell("z", "markdown", "z\n"),
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("y", "markdown", "y\n"),
            notebook_cell("b", "markdown", "b\n"),
        ],
    );
    let merged = merge_notebooks(&base, &ours, &theirs).unwrap();
    assert!(merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    let ids: Vec<&str> = value["cells"]
        .as_array()
        .unwrap()
        .iter()
        .map(|cell| cell["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["z", "a", "x", "y", "b"]);
}

#[test]
fn index_merge_honors_deletions_and_delete_edit_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let without_ids = |cells: Vec<Value>| {
        cells
            .into_iter()
            .map(|mut cell| {
                cell.as_object_mut().unwrap().remove("id");
                cell
            })
            .collect::<Vec<_>>()
    };
    let base = write_notebook(
        dir.path(),
        "base.ipynb",
        without_ids(vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b\n"),
        ]),
    );
    let ours_deleted = write_notebook(
        dir.path(),
        "ours_deleted.ipynb",
        without_ids(vec![notebook_cell("a", "markdown", "a\n")]),
    );
    let theirs_unchanged = base.clone();
    let merged = merge_notebooks(&base, &ours_deleted, &theirs_unchanged).unwrap();
    assert!(merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    assert_eq!(value["cells"].as_array().unwrap().len(), 1);

    let theirs_edited = write_notebook(
        dir.path(),
        "theirs_edited.ipynb",
        without_ids(vec![
            notebook_cell("a", "markdown", "a\n"),
            notebook_cell("b", "markdown", "b changed\n"),
        ]),
    );
    let merged = merge_notebooks(&base, &ours_deleted, &theirs_edited).unwrap();
    assert!(!merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    assert_eq!(value["cells"].as_array().unwrap().len(), 2);
}

#[test]
fn merge_falls_back_to_index_for_duplicate_ids() {
    let dir = tempfile::tempdir().unwrap();
    let cells = vec![
        notebook_cell("dup", "markdown", "first\n"),
        notebook_cell("dup", "markdown", "second\n"),
    ];
    let base = write_notebook(dir.path(), "base.ipynb", cells.clone());
    let ours = write_notebook(dir.path(), "ours.ipynb", cells.clone());
    let theirs = write_notebook(dir.path(), "theirs.ipynb", cells);
    let merged = merge_notebooks(&base, &ours, &theirs).unwrap();
    assert!(merged.clean);
    let value: Value = serde_json::from_str(&merged.text).unwrap();
    assert_eq!(value["cells"].as_array().unwrap().len(), 2);
}

#[test]
fn reports_source_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_notebook(
        dir.path(),
        "base.ipynb",
        vec![notebook_cell("a", "markdown", "base\n")],
    );
    let ours = write_notebook(
        dir.path(),
        "ours.ipynb",
        vec![notebook_cell("a", "markdown", "ours\n")],
    );
    let theirs = write_notebook(
        dir.path(),
        "theirs.ipynb",
        vec![notebook_cell("a", "markdown", "theirs\n")],
    );
    let merged = merge_notebooks(&base, &ours, &theirs).unwrap();
    assert!(!merged.clean);
    assert!(merged.text.contains("<<<<<<< ours"));
    assert!(merged.text.contains(">>>>>>> theirs"));
}
