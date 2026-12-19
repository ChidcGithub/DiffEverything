//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn compares_csv_cells() {
    let left = b"name,age,team\nAlice,30,red\nBob,25,blue\n";
    let right = b"name,age,team\nAlice,31,red\nBob,25,blue\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert_eq!(diff.rows.len(), 1);
    assert_eq!(diff.rows[0].kind, RowChangeKind::Changed);
    assert_eq!(diff.rows[0].cells[0].column, "age");
    assert_eq!(diff.rows[0].cells[0].left.as_deref(), Some("30"));
    assert_eq!(diff.rows[0].cells[0].right.as_deref(), Some("31"));
}

#[test]
fn reports_fields_beyond_the_header() {
    let left = b"a,b\n1,2,3\n";
    let right = b"a,b\n1,2,4\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert_eq!(diff.rows.len(), 1, "{diff:?}");
    assert_eq!(diff.rows[0].kind, RowChangeKind::Changed);
    let extra = diff.rows[0]
        .cells
        .iter()
        .find(|cell| cell.column == "column 3")
        .expect("third field should be compared");
    assert_eq!(extra.left.as_deref(), Some("3"));
    assert_eq!(extra.right.as_deref(), Some("4"));

    let shorter = compare_tables(left, b"a,b\n1,2\n", "csv", None, 100).unwrap();
    assert_eq!(shorter.rows.len(), 1, "{shorter:?}");
    assert!(
        shorter.rows[0]
            .cells
            .iter()
            .any(|cell| cell.column == "column 3" && cell.right.as_deref() == Some(""))
    );
}

#[test]
fn reports_added_and_removed_rows() {
    let left = b"id,name\n1,Alice\n2,Bob\n";
    let right = b"id,name\n1,Alice\n3,Carol\n";
    let diff = compare_tables(left, right, "csv", Some("id"), 100).unwrap();
    assert_eq!(diff.rows.len(), 2);
    assert!(
        diff.rows
            .iter()
            .any(|row| row.key == "2" && row.kind == RowChangeKind::Removed)
    );
    assert!(
        diff.rows
            .iter()
            .any(|row| row.key == "3" && row.kind == RowChangeKind::Added)
    );
}

#[test]
fn aligns_columns_by_name() {
    let left = b"id,name\n1,Alice\n";
    let right = b"name,id\nAlice,1\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert!(diff.rows.is_empty());
}

#[test]
fn duplicate_headers_do_not_collide_with_real_names() {
    let left = b"a,a,a #2\n1,x,keep\n";
    let right = b"a,a,a #2\n1,y,keep\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert_eq!(diff.rows.len(), 1, "{diff:?}");
    assert!(
        diff.rows[0]
            .cells
            .iter()
            .any(|cell| cell.left.as_deref() == Some("x") && cell.right.as_deref() == Some("y")),
        "{diff:?}"
    );
}

#[test]
fn decodes_bom_and_keeps_duplicate_keys() {
    let left = b"\xEF\xBB\xBFid,name\n1,Alice\n1,Alice2\n";
    let right = b"id,name\n1,Alice\n1,Alicia\n";
    let diff = compare_tables(left, right, "csv", Some("id"), 100).unwrap();
    assert_eq!(diff.duplicate_keys, vec!["1".to_string()]);
    let row = diff
        .rows
        .iter()
        .find(|row| row.key == "1#2")
        .expect("second occurrence should be compared");
    assert_eq!(row.kind, RowChangeKind::Changed);
    assert_eq!(row.cells[0].column, "name");
    assert_eq!(row.cells[0].left.as_deref(), Some("Alice2"));
    assert_eq!(row.cells[0].right.as_deref(), Some("Alicia"));
}

#[test]
fn input_row_cap_stops_parsing_and_marks_truncation() {
    let data = b"value\n1\n2\n3\n4\n";
    let table = parse_table(data, "csv", 2).unwrap();
    assert_eq!(table.rows.len(), 2);
    assert!(table.input_truncated);
}

#[test]
fn infers_a_unique_column_for_row_alignment() {
    let left = b"id,name\n1,Alice\n2,Bob\n";
    let right = b"name,id\nBob,2\nAlice,1\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert_eq!(diff.implicit_key.as_deref(), Some("id"));
    assert!(diff.rows.is_empty(), "{:?}", diff.rows);
}

#[test]
fn aligns_inserted_rows_without_shifting_later_rows() {
    let left = b"id,name\n1,Alice\n2,Bob\n3,Carol\n";
    let right = b"id,name\n0,Zoe\n1,Alice\n2,Bob\n3,Carol\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert_eq!(diff.rows.len(), 1, "{:?}", diff.rows);
    assert_eq!(diff.rows[0].kind, RowChangeKind::Added);
    assert_eq!(diff.rows[0].key, "0");
}

#[test]
fn reports_column_moves() {
    let left = b"id,name,age\n1,Alice,30\n";
    let right = b"name,id,age\nAlice,1,30\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert!(diff.rows.is_empty(), "{:?}", diff.rows);
    assert_eq!(diff.columns_moved.len(), 1, "{:?}", diff.columns_moved);
}

#[test]
fn handles_tsv() {
    let left = b"id\tname\n1\tAlice\n";
    let right = b"id\tname\n1\tAlicia\n";
    let diff = compare_tables(left, right, "tsv", None, 100).unwrap();
    assert_eq!(diff.delimiter, '\t');
    assert_eq!(diff.rows[0].cells[0].column, "name");
}

#[test]
fn detects_delimiters_outside_quoted_fields() {
    let left = b"\"name,full\";\"team,code\"\nAlice;A\n";
    let right = b"\"name,full\";\"team,code\"\nAlice;B\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert_eq!(diff.delimiter, ';');
    assert_eq!(diff.rows.len(), 1, "{diff:?}");
    assert_eq!(diff.rows[0].cells.len(), 1, "{diff:?}");
    assert_eq!(diff.rows[0].cells[0].column, "team,code");
    assert_eq!(diff.rows[0].cells[0].left.as_deref(), Some("A"));
    assert_eq!(diff.rows[0].cells[0].right.as_deref(), Some("B"));

    let left = b"\"line1\nline2\";value\n1;2\n";
    let right = b"\"line1\nline2\";value\n1;3\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert_eq!(diff.delimiter, ';');
    assert_eq!(diff.rows.len(), 1, "{diff:?}");
    assert_eq!(diff.rows[0].cells.len(), 1, "{diff:?}");
    assert_eq!(diff.rows[0].cells[0].column, "value");
    assert_eq!(diff.rows[0].cells[0].left.as_deref(), Some("2"));
    assert_eq!(diff.rows[0].cells[0].right.as_deref(), Some("3"));
}

#[test]
fn aligns_rows_by_common_columns_when_columns_are_reordered_and_ignored() {
    let left = b"id,notes,name\n1,x,Alice\n2,y,Bob\n2,z,Bob\n";
    let right = b"name,id,notes\nBob,2,q\nAlice,1,p\nBob,2,r\n";
    let ignored = vec![" notes ".to_string()];
    let options = TableCompareOptions {
        key_column: None,
        ignore_columns: &ignored,
        numeric_tolerance: 0.0,
    };
    let diff = compare_tables_with_options(left, right, "csv", &options, 100).unwrap();
    assert!(diff.implicit_key.is_none(), "{diff:?}");
    assert_eq!(diff.rows.len(), 1, "{diff:?}");
    assert_eq!(diff.rows[0].kind, RowChangeKind::Moved);
    assert_eq!(diff.rows[0].key, "row 2");
}

#[test]
fn compares_extra_fields_when_header_widths_differ() {
    let left = b"a,b,c\n1,2,3,5\n";
    let right = b"a,b\n1,2,4,6\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert_eq!(diff.columns_removed, vec!["c".to_string()]);
    assert_eq!(diff.rows.len(), 1, "{diff:?}");
    assert_eq!(diff.rows[0].kind, RowChangeKind::Changed);
    let extra = diff.rows[0]
        .cells
        .iter()
        .find(|cell| cell.column == "column 4")
        .expect("fourth field should be compared beyond both headers");
    assert_eq!(extra.left.as_deref(), Some("5"));
    assert_eq!(extra.right.as_deref(), Some("6"));

    let missing = compare_tables(left, b"a,b\n1,2,4\n", "csv", None, 100).unwrap();
    assert_eq!(missing.rows.len(), 1, "{missing:?}");
    assert!(
        missing.rows[0]
            .cells
            .iter()
            .any(|cell| cell.column == "column 4"
                && cell.left.as_deref() == Some("5")
                && cell.right.as_deref() == Some("")),
        "{missing:?}"
    );
}

#[test]
fn row_signatures_do_not_collide_on_embedded_separators() {
    let left = b"a,b\n\"x\x1fy\",\n\"x\x1fy\",\n";
    let right = b"a,b\nx,\"y\x1f\"\nx,\"y\x1f\"\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert!(diff.implicit_key.is_none(), "{diff:?}");
    assert_eq!(diff.rows.len(), 2, "{diff:?}");
    for row in &diff.rows {
        assert_eq!(row.kind, RowChangeKind::Changed);
        assert_eq!(row.cells.len(), 2, "{diff:?}");
        assert!(
            row.cells.iter().any(|cell| {
                cell.column == "a"
                    && cell.left.as_deref() == Some("x\x1fy")
                    && cell.right.as_deref() == Some("x")
            }),
            "{diff:?}"
        );
    }
}

#[test]
fn pairs_unmatched_rows_by_similarity_before_position() {
    let left = b"id,name,team\n1,Alice,red\n1,Bob,blue\n2,Bob,blue\n";
    let right = b"id,name,team\n0,Zoe,green\n1,Alicia,red\n1,Bob,blue\n2,Bob,blue\n";
    let diff = compare_tables(left, right, "csv", None, 100).unwrap();
    assert!(diff.implicit_key.is_none(), "{diff:?}");
    assert_eq!(diff.rows.len(), 2, "{diff:?}");
    let added = diff
        .rows
        .iter()
        .find(|row| row.key == "row 1")
        .expect("inserted row should be reported");
    assert_eq!(added.kind, RowChangeKind::Added);
    assert_eq!(added.cells.len(), 3, "{added:?}");
    let changed = diff
        .rows
        .iter()
        .find(|row| row.key == "row 2")
        .expect("modified row should align with its similar counterpart");
    assert_eq!(changed.kind, RowChangeKind::Changed);
    assert_eq!(changed.cells.len(), 1, "{changed:?}");
    assert_eq!(changed.cells[0].column, "name");
    assert_eq!(changed.cells[0].left.as_deref(), Some("Alice"));
    assert_eq!(changed.cells[0].right.as_deref(), Some("Alicia"));
}

#[test]
fn honors_ignored_columns_and_numeric_tolerance() {
    let left = b"id,amount,notes\n1,10.00,old\n2,20.00,same\n";
    let right = b"id,amount,notes\n1,10.004,new\n2,20.05,same\n";
    let ignored = vec![" notes ".to_string()];
    let options = TableCompareOptions {
        key_column: Some("id"),
        ignore_columns: &ignored,
        numeric_tolerance: 0.01,
    };
    let diff = compare_tables_with_options(left, right, "csv", &options, 100).unwrap();
    assert_eq!(diff.rows.len(), 1, "{diff:?}");
    assert_eq!(diff.rows[0].key, "2");
    assert_eq!(diff.rows[0].kind, RowChangeKind::Changed);
    assert_eq!(diff.rows[0].cells.len(), 1, "{diff:?}");
    assert_eq!(diff.rows[0].cells[0].column, "amount");
    assert_eq!(diff.rows[0].cells[0].left.as_deref(), Some("20.00"));
    assert_eq!(diff.rows[0].cells[0].right.as_deref(), Some("20.05"));
}

#[test]
fn trims_key_values_for_consistent_row_alignment() {
    let left = b"id,name\n 1 ,Alice\n";
    let right = b"id,name\n1,Alicia\n";
    let diff = compare_tables(left, right, "csv", Some("id"), 100).unwrap();
    assert_eq!(diff.rows.len(), 1, "{diff:?}");
    assert_eq!(diff.rows[0].key, "1");
    assert_eq!(diff.rows[0].kind, RowChangeKind::Changed);
    assert!(
        diff.rows[0].cells.iter().any(|cell| {
            cell.column == "name"
                && cell.left.as_deref() == Some("Alice")
                && cell.right.as_deref() == Some("Alicia")
        }),
        "{diff:?}"
    );
}

#[test]
fn numeric_tolerance_handles_infinite_values_and_invalid_tolerance() {
    assert!(values_equal("1.00", "1.004", 0.01));
    assert!(!values_equal("1.00", "1.02", 0.01));
    assert!(values_equal("inf", "1e400", 0.01));
    assert!(!values_equal("inf", "-inf", 0.01));
    assert!(!values_equal("1", "1.0", f64::INFINITY));
}

#[test]
fn skips_column_move_detection_for_pathological_headers() {
    let left_headers: Vec<String> = (0..2001).map(|index| format!("c{index}")).collect();
    let mut right_headers = left_headers.clone();
    right_headers.swap(0, 1);
    let left = format!(
        "{}\n{}\n",
        left_headers.join(","),
        vec!["1"; 2001].join(",")
    );
    let right = format!(
        "{}\n{}\n",
        right_headers.join(","),
        vec!["1"; 2001].join(",")
    );
    let diff = compare_tables(left.as_bytes(), right.as_bytes(), "csv", None, 100).unwrap();
    assert!(diff.columns_moved.is_empty(), "{:?}", diff.columns_moved);
    assert!(diff.rows.is_empty(), "{:?}", diff.rows);
}
