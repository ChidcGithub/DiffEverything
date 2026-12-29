//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn detects_sheet_reordering() {
    let left = vec!["Beta".to_string(), "Alpha".to_string()];
    let right = vec!["Alpha".to_string(), "Beta".to_string()];
    let moves = detect_sheet_moves(&left, &right, &left, &right);
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(moves[0].left_index + moves[0].right_index, 3);
}

#[test]
fn unchanged_sheet_order_is_not_a_move() {
    let left = vec!["Alpha".to_string(), "Beta".to_string()];
    let right = left.clone();
    assert!(detect_sheet_moves(&left, &right, &left, &right).is_empty());
}

#[test]
fn aligns_inserted_rows_before_comparing_cells() {
    let left = Sheet::from_cells(
        2,
        2,
        vec![
            vec![Some("Alice".into()), Some("1".into())],
            vec![Some("Bob".into()), Some("2".into())],
        ],
        vec![vec![None, None], vec![None, None]],
        false,
    );
    let right = Sheet::from_cells(
        3,
        2,
        vec![
            vec![Some("Zoe".into()), Some("0".into())],
            vec![Some("Alice".into()), Some("1".into())],
            vec![Some("Bob".into()), Some("2".into())],
        ],
        vec![vec![None, None], vec![None, None], vec![None, None]],
        false,
    );
    let (cells, _rows_moved, _columns_moved, truncated) = compare_sheet_cells(
        &left,
        &right,
        false,
        100,
        &std::collections::BTreeSet::new(),
    );
    assert!(!truncated);
    assert_eq!(cells.len(), 2, "{cells:?}");
    assert!(cells.iter().all(|cell| cell.left.is_none()));
    assert_eq!(cells[0].column, "A1");
    assert_eq!(cells[1].column, "B1");
}

#[test]
fn reports_moved_rows_without_cell_changes() {
    let left = Sheet::from_cells(
        3,
        1,
        vec![
            vec![Some("Alpha".into())],
            vec![Some("Beta".into())],
            vec![Some("Gamma".into())],
        ],
        vec![vec![None], vec![None], vec![None]],
        false,
    );
    let right = Sheet::from_cells(
        3,
        1,
        vec![
            vec![Some("Gamma".into())],
            vec![Some("Alpha".into())],
            vec![Some("Beta".into())],
        ],
        vec![vec![None], vec![None], vec![None]],
        false,
    );
    let (cells, rows_moved, columns_moved, truncated) = compare_sheet_cells(
        &left,
        &right,
        false,
        100,
        &std::collections::BTreeSet::new(),
    );
    assert!(!truncated);
    assert!(cells.is_empty(), "{cells:?}");
    assert!(columns_moved.is_empty());
    assert_eq!(rows_moved.len(), 1, "{rows_moved:?}");
    assert_eq!(rows_moved[0].left_row, 3);
    assert_eq!(rows_moved[0].right_row, 1);
}

#[test]
fn reports_moved_columns_without_cell_changes() {
    let left = Sheet::from_cells(
        2,
        3,
        vec![
            vec![Some("A1".into()), Some("B1".into()), Some("C1".into())],
            vec![Some("A2".into()), Some("B2".into()), Some("C2".into())],
        ],
        vec![vec![None, None, None], vec![None, None, None]],
        false,
    );
    let right = Sheet::from_cells(
        2,
        3,
        vec![
            vec![Some("C1".into()), Some("A1".into()), Some("B1".into())],
            vec![Some("C2".into()), Some("A2".into()), Some("B2".into())],
        ],
        vec![vec![None, None, None], vec![None, None, None]],
        false,
    );
    let (cells, rows_moved, columns_moved, truncated) = compare_sheet_cells(
        &left,
        &right,
        false,
        100,
        &std::collections::BTreeSet::new(),
    );
    assert!(!truncated);
    assert!(cells.is_empty(), "{cells:?}");
    assert!(rows_moved.is_empty());
    assert_eq!(columns_moved.len(), 1, "{columns_moved:?}");
    assert_eq!(columns_moved[0].left_column, "C");
    assert_eq!(columns_moved[0].right_column, "A");
}

#[test]
fn sparse_sheet_preflight_rejects_the_dense_bounding_box() {
    use rust_xlsxwriter::Workbook;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sparse.xlsx");
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write(0, 0, "near").unwrap();
    sheet.write(1_048_575, 16_383, "far").unwrap();
    workbook.save(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let package = Package::new(&bytes).unwrap();
    let metadata = read_xlsx_metadata(&package).unwrap();
    let (min_row, max_row, min_column, max_column) =
        metadata.sheets["Sheet1"].used_range.expect("used range");
    assert!(min_row == 0 && min_column == 0);
    assert!(max_row == 1_048_575 && max_column == 16_383);

    let diff = compare_workbooks(&bytes, &bytes, "xlsx", 100, false, &[]).unwrap();
    assert!(diff.input_truncated, "{diff:?}");
}

#[test]
fn workbook_cell_budget_is_shared_across_sheets() {
    use rust_xlsxwriter::Workbook;

    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.xlsx");
    let right = dir.path().join("right.xlsx");
    for (path, suffix) in [(&left, "L"), (&right, "R")] {
        let mut workbook = Workbook::new();
        for sheet_name in ["One", "Two"] {
            let sheet = workbook.add_worksheet();
            sheet.set_name(sheet_name).unwrap();
            sheet.write(0, 0, format!("{suffix}-{sheet_name}")).unwrap();
        }
        workbook.save(path).unwrap();
    }
    let left_bytes = std::fs::read(&left).unwrap();
    let right_bytes = std::fs::read(&right).unwrap();
    let diff = compare_workbooks(&left_bytes, &right_bytes, "xlsx", 1, false, &[]).unwrap();
    let total: usize = diff.sheets.iter().map(|sheet| sheet.cells.len()).sum();
    assert_eq!(total, 1, "{diff:?}");
    assert!(diff.truncated);
}

#[test]
fn detects_xlsx_conditional_formatting() {
    use rust_xlsxwriter::{ConditionalFormatCell, ConditionalFormatCellRule, Format, Workbook};

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.xlsx");
    let new = dir.path().join("new.xlsx");

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write(0, 0, 10).unwrap();
    let rule = ConditionalFormatCell::new()
        .set_rule(ConditionalFormatCellRule::GreaterThan(50))
        .set_format(Format::new().set_background_color("FFC7CE"));
    sheet.add_conditional_format(0, 0, 2, 0, &rule).unwrap();
    workbook.save(&old).unwrap();

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write(0, 0, 10).unwrap();
    workbook.save(&new).unwrap();

    let left = std::fs::read(&old).unwrap();
    let right = std::fs::read(&new).unwrap();
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    assert!(
        diff.sheets
            .iter()
            .any(|sheet| !sheet.conditional_formats_removed.is_empty()),
        "{:?}",
        diff.sheets
    );
}

#[test]
fn detects_xlsx_conditional_format_style_changes() {
    use rust_xlsxwriter::{ConditionalFormatCell, ConditionalFormatCellRule, Format, Workbook};

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.xlsx");
    let new = dir.path().join("new.xlsx");

    for (path, color) in [(&old, "FFC7CE"), (&new, "C6EFCE")] {
        let mut workbook = Workbook::new();
        let sheet = workbook.add_worksheet();
        sheet.write(0, 0, 10).unwrap();
        let rule = ConditionalFormatCell::new()
            .set_rule(ConditionalFormatCellRule::GreaterThan(50))
            .set_format(Format::new().set_background_color(color));
        sheet.add_conditional_format(0, 0, 2, 0, &rule).unwrap();
        workbook.save(path).unwrap();
    }

    let left = std::fs::read(&old).unwrap();
    let right = std::fs::read(&new).unwrap();
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    assert!(
        diff.sheets.iter().any(|sheet| {
            !sheet.conditional_formats_added.is_empty()
                || !sheet.conditional_formats_removed.is_empty()
        }),
        "{:?}",
        diff.sheets
    );
}

#[test]
fn detects_xlsx_merges_and_defined_names() {
    use rust_xlsxwriter::{Format, Workbook};

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.xlsx");
    let new = dir.path().join("new.xlsx");

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write(0, 0, "Merged").unwrap();
    sheet
        .merge_range(0, 0, 1, 1, "Merged", &Format::new())
        .unwrap();
    workbook.define_name("Total", "=Sheet1!$A$1").unwrap();
    workbook.save(&old).unwrap();

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write(0, 0, "Merged").unwrap();
    workbook.save(&new).unwrap();

    let left = std::fs::read(&old).unwrap();
    let right = std::fs::read(&new).unwrap();
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    assert!(
        diff.defined_names
            .iter()
            .any(|change| change.path == "defined_name/Total"),
        "{:?}",
        diff.defined_names
    );
    assert!(
        diff.sheets
            .iter()
            .any(|sheet| !sheet.merges_removed.is_empty()),
        "{:?}",
        diff.sheets
    );
}

#[test]
fn column_names_are_spreadsheet_style() {
    assert_eq!(column_name(0), "A");
    assert_eq!(column_name(25), "Z");
    assert_eq!(column_name(26), "AA");
    assert_eq!(column_name(27), "AB");
    assert_eq!(column_name(701), "ZZ");
    assert_eq!(column_name(702), "AAA");
}

#[test]
fn hidden_xlsx_columns_use_zero_based_spreadsheet_names() {
    use rust_xlsxwriter::Workbook;

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.xlsx");
    let new = dir.path().join("new.xlsx");

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write(0, 0, "value").unwrap();
    sheet.set_column_hidden(0).unwrap();
    workbook.save(&old).unwrap();

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write(0, 0, "value").unwrap();
    workbook.save(&new).unwrap();

    let left = std::fs::read(&old).unwrap();
    let right = std::fs::read(&new).unwrap();
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    let sheet = &diff.sheets[0];
    assert!(
        sheet.hidden_dimensions.iter().any(|change| {
            change.path == "Sheet1/column[A]/hidden"
                && change.left.as_deref() == Some("true")
                && change.right.as_deref() == Some("false")
        }),
        "{:?}",
        sheet.hidden_dimensions
    );
    assert!(
        !sheet
            .hidden_dimensions
            .iter()
            .any(|change| change.path.contains("column[B]")),
        "{:?}",
        sheet.hidden_dimensions
    );
}

#[test]
fn detects_xlsx_chart_changes_and_resolves_drawing_paths() {
    use rust_xlsxwriter::{Chart, ChartType, Workbook};

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.xlsx");
    let new = dir.path().join("new.xlsx");

    for (path, chart_type) in [(&old, ChartType::Column), (&new, ChartType::Line)] {
        let mut workbook = Workbook::new();
        let sheet = workbook.add_worksheet();
        sheet.write(0, 0, 10).unwrap();
        sheet.write(1, 0, 20).unwrap();
        sheet.write(2, 0, 30).unwrap();
        let mut chart = Chart::new(chart_type);
        chart.add_series().set_values("Sheet1!$A$1:$A$3");
        chart.title().set_name("Revenue");
        sheet.insert_chart(0, 2, &chart).unwrap();
        workbook.save(path).unwrap();
    }

    let left = std::fs::read(&old).unwrap();
    let right = std::fs::read(&new).unwrap();
    let package = Package::new(&left).unwrap();
    let metadata = read_xlsx_metadata(&package).unwrap();
    let sheet_meta = &metadata.sheets["Sheet1"];
    assert!(
        sheet_meta.drawings.contains("xl/drawings/drawing1.xml"),
        "{:?}",
        sheet_meta.drawings
    );
    assert!(
        sheet_meta.charts.contains_key("xl/charts/chart1.xml"),
        "{:?}",
        sheet_meta.charts
    );

    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    let sheet = &diff.sheets[0];
    assert!(sheet.cells.is_empty(), "{:?}", sheet.cells);
    assert!(
        sheet
            .chart_changes
            .iter()
            .any(|change| change.path == "Sheet1/chart[xl/charts/chart1.xml]"),
        "{:?}",
        sheet.chart_changes
    );
}

#[test]
fn detects_xlsx_conditional_format_color_scale_changes() {
    use rust_xlsxwriter::{ConditionalFormat2ColorScale, Workbook};

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.xlsx");
    let new = dir.path().join("new.xlsx");

    for (path, min_color, max_color) in [(&old, "F8696B", "63BE7B"), (&new, "FF0000", "00FF00")] {
        let mut workbook = Workbook::new();
        let sheet = workbook.add_worksheet();
        sheet.write(0, 0, 10).unwrap();
        let rule = ConditionalFormat2ColorScale::new()
            .set_minimum_color(min_color)
            .set_maximum_color(max_color);
        sheet.add_conditional_format(0, 0, 2, 0, &rule).unwrap();
        workbook.save(path).unwrap();
    }

    let left = std::fs::read(&old).unwrap();
    let right = std::fs::read(&new).unwrap();
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    let sheet = &diff.sheets[0];
    assert!(
        !sheet.conditional_formats_added.is_empty()
            || !sheet.conditional_formats_removed.is_empty(),
        "{:?}",
        sheet
    );
}

#[test]
fn detects_xlsx_conditional_formula_operator_changes() {
    use rust_xlsxwriter::{ConditionalFormatFormula, Format, Workbook};

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.xlsx");
    let new = dir.path().join("new.xlsx");

    for (path, formula) in [(&old, "=$A$1>5"), (&new, "=$A$1<5")] {
        let mut workbook = Workbook::new();
        let sheet = workbook.add_worksheet();
        sheet.write(0, 0, 10).unwrap();
        let rule = ConditionalFormatFormula::new()
            .set_rule(formula)
            .set_format(Format::new().set_background_color("FFC7CE"));
        sheet.add_conditional_format(0, 0, 2, 0, &rule).unwrap();
        workbook.save(path).unwrap();
    }

    let left = std::fs::read(&old).unwrap();
    let right = std::fs::read(&new).unwrap();
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    let sheet = &diff.sheets[0];
    assert!(
        !sheet.conditional_formats_added.is_empty()
            && !sheet.conditional_formats_removed.is_empty(),
        "{:?}",
        sheet
    );
}

#[test]
fn scopes_xlsx_defined_names_to_their_sheets() {
    use rust_xlsxwriter::Workbook;

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.xlsx");
    let new = dir.path().join("new.xlsx");

    for (path, sheet_name) in [(&old, "Sheet1"), (&new, "Sheet2")] {
        let mut workbook = Workbook::new();
        workbook.add_worksheet();
        workbook.add_worksheet();
        workbook
            .define_name(format!("{sheet_name}!Local"), "=Sheet1!$A$1")
            .unwrap();
        workbook.save(path).unwrap();
    }

    let left = std::fs::read(&old).unwrap();
    let right = std::fs::read(&new).unwrap();
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    assert!(
        diff.defined_names.iter().any(|change| {
            change.path == "defined_name/Sheet1!Local"
                && change.left.is_some()
                && change.right.is_none()
        }),
        "{:?}",
        diff.defined_names
    );
    assert!(
        diff.defined_names.iter().any(|change| {
            change.path == "defined_name/Sheet2!Local"
                && change.left.is_none()
                && change.right.is_some()
        }),
        "{:?}",
        diff.defined_names
    );
}

#[test]
fn decodes_xml_entities_in_xlsx_defined_names() {
    use rust_xlsxwriter::Workbook;

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.xlsx");
    let new = dir.path().join("new.xlsx");

    for (path, formula) in [(&old, "=\"a&b\""), (&new, "=\"ab\"")] {
        let mut workbook = Workbook::new();
        workbook.add_worksheet();
        workbook.define_name("Label", formula).unwrap();
        workbook.save(path).unwrap();
    }

    let left = std::fs::read(&old).unwrap();
    let right = std::fs::read(&new).unwrap();
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    let change = diff
        .defined_names
        .iter()
        .find(|change| change.path == "defined_name/Label")
        .unwrap_or_else(|| panic!("missing defined name change: {:?}", diff.defined_names));
    assert_eq!(change.left.as_deref(), Some("\"a&b\""));
    assert_eq!(change.right.as_deref(), Some("\"ab\""));
}

#[test]
fn renames_duplicate_sheets_one_to_one() {
    use rust_xlsxwriter::Workbook;

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.xlsx");
    let new = dir.path().join("new.xlsx");

    let mut workbook = Workbook::new();
    for sheet_name in ["A", "B"] {
        let sheet = workbook.add_worksheet();
        sheet.set_name(sheet_name).unwrap();
        sheet.write(0, 0, "same").unwrap();
    }
    workbook.save(&old).unwrap();

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.set_name("C").unwrap();
    sheet.write(0, 0, "same").unwrap();
    workbook.save(&new).unwrap();

    let left = std::fs::read(&old).unwrap();
    let right = std::fs::read(&new).unwrap();
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    assert_eq!(diff.sheets_renamed.len(), 1, "{:?}", diff.sheets_renamed);
    assert_eq!(diff.sheets_renamed[0].to, "C", "{:?}", diff.sheets_renamed);
    assert_eq!(diff.sheets_removed.len(), 1, "{:?}", diff.sheets_removed);
    assert!(diff.sheets_added.is_empty(), "{:?}", diff.sheets_added);
}

#[test]
fn row_and_sheet_fingerprints_do_not_collide_on_embedded_separators() {
    let left = Sheet::from_cells(
        1,
        2,
        vec![vec![Some("x".into()), Some("y\u{1f}\u{1e}".into())]],
        vec![vec![None, None]],
        false,
    );
    let right = Sheet::from_cells(
        1,
        2,
        vec![vec![Some("x\u{1f}\u{1e}y".into()), None]],
        vec![vec![None, None]],
        false,
    );
    let ignored = std::collections::BTreeSet::new();
    let (left_signature, left_has_content) = sheet_row_signature(&left, 0, false, &ignored);
    let (right_signature, right_has_content) = sheet_row_signature(&right, 0, false, &ignored);
    assert!(left_has_content && right_has_content);
    assert_ne!(left_signature, right_signature);
    assert_ne!(left.fingerprint(), right.fingerprint());
}

#[test]
fn formula_normalization_preserves_string_literals() {
    assert_eq!(
        normalize_formula(" =if( a1 > 0 , \"A B\" , \"C\" ) "),
        "=IF(A1>0,\"A B\",\"C\")"
    );
    assert_ne!(normalize_formula("=\"A B\""), normalize_formula("=\"AB\""));
    assert_ne!(normalize_formula("=\"a\""), normalize_formula("=\"A\""));
    assert_eq!(
        normalize_formula("=\"a\"\"b\""),
        normalize_formula(" = \"a\"\"b\" ")
    );
}

fn xlsx_bytes(sheet_xml: &str, shared_xml: Option<&str>) -> Vec<u8> {
    use std::io::Write as _;
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default();
        let mut add = |name: &str, data: &str| {
            writer.start_file(name, options).unwrap();
            writer.write_all(data.as_bytes()).unwrap();
        };
        let content_types = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
        add("[Content_Types].xml", content_types);
        add(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        );
        add(
            "xl/workbook.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        );
        let shared_rel = if shared_xml.is_some() {
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/>"#
        } else {
            ""
        };
        let rels = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>{shared_rel}</Relationships>"#
        );
        add("xl/_rels/workbook.xml.rels", &rels);
        if let Some(shared_xml) = shared_xml {
            add("xl/sharedStrings.xml", shared_xml);
        }
        add("xl/worksheets/sheet1.xml", sheet_xml);
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

#[test]
fn fast_xlsx_parser_matches_calamine_values() {
    let shared = r#"<?xml version="1.0" encoding="UTF-8"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>hello</t></si><si><t>A &amp; B &lt; C &gt; D</t></si><si><r><t>rich one</t></r><r><t xml:space="preserve"> rich two</t></r></si><si><t></t></si></sst>"#;
    let sheet = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1" t="s"><v>2</v></c><c r="D1" t="inlineStr"><is><t>A &amp; B</t></is></c><c r="E1" t="inlineStr"><is><r><t>in</t></r><r><t>line</t></r></is></c><c r="F1"><v>2.5</v></c><c r="G1"><v>3</v></c><c r="H1" t="b"><v>1</v></c><c r="I1" t="b"><v>0</v></c><c r="J1" t="s"><v>3</v></c></row></sheetData></worksheet>"#;
    let bytes = xlsx_bytes(sheet, Some(shared));
    let package = Package::new(&bytes).unwrap();
    let metadata = read_xlsx_metadata(&package).unwrap();
    assert!(
        metadata.fast_path_ok,
        "simple workbook should use the fast path"
    );
    let (fast, fast_truncated) =
        read_xlsx_workbook_fast(&package, &metadata, 100, 64 * 1024 * 1024)
            .unwrap()
            .unwrap();
    let (calamine, calamine_truncated) =
        read_workbook(&bytes, 100, Some(&metadata), false, 64 * 1024 * 1024).unwrap();
    assert_eq!(fast_truncated, calamine_truncated);
    assert_eq!(fast.names(), calamine.names());
    let fast_sheet = fast.sheet("Sheet1").unwrap();
    let calamine_sheet = calamine.sheet("Sheet1").unwrap();
    assert_eq!((fast_sheet.rows, fast_sheet.columns), (1, 10));
    assert_eq!(
        (fast_sheet.rows, fast_sheet.columns),
        (calamine_sheet.rows, calamine_sheet.columns)
    );
    for row in 0..fast_sheet.rows {
        for column in 0..fast_sheet.columns {
            assert_eq!(
                fast_sheet.value_ref(row, column),
                calamine_sheet.value_ref(row, column),
                "cell ({row}, {column})"
            );
        }
    }
    assert_eq!(fast_sheet.value_ref(0, 1), Some("A & B < C > D"));
    assert_eq!(fast_sheet.value_ref(0, 2), Some("rich one rich two"));
    assert_eq!(fast_sheet.value_ref(0, 3), Some("A & B"));
    assert_eq!(fast_sheet.value_ref(0, 5), Some("2.5"));
    assert_eq!(fast_sheet.value_ref(0, 6), Some("3"));
    assert_eq!(fast_sheet.value_ref(0, 7), Some("true"));
    assert_eq!(fast_sheet.value_ref(0, 9), None);
}

#[test]
fn fast_xlsx_parser_falls_back_for_formulas_and_styles() {
    let shared = std::sync::Arc::new(FastStringTable::default());
    let base = |cell: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1">{cell}</row></sheetData></worksheet>"#
        )
    };
    assert!(
        parse_xlsx_sheet_xml(
            &base(r#"<c r="A1"><f>1+2</f><v>3</v></c>"#),
            &shared,
            1_000_000,
            1_000_000
        )
        .is_none()
    );
    assert!(
        parse_xlsx_sheet_xml(
            &base(r#"<c r="A1" s="1"><v>3</v></c>"#),
            &shared,
            1_000_000,
            1_000_000
        )
        .is_none()
    );
    assert!(
        parse_xlsx_sheet_xml(
            &base(r#"<c r="A1"><v>3</v></c>"#),
            &shared,
            1_000_000,
            1_000_000
        )
        .is_some()
    );
}

#[test]
fn fast_xlsx_parser_handles_empty_elements_and_limits() {
    let shared = std::sync::Arc::new(FastStringTable::default());
    let wrap = |body: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{body}</sheetData></worksheet>"#
        )
    };

    let parsed = parse_xlsx_sheet_xml(
        &wrap(r#"<row r="1"/><row><c><v>1</v></c><c/><c><v>2</v></c></row>"#),
        &shared,
        1_000_000,
        1_000_000,
    )
    .unwrap()
    .unwrap();
    assert_eq!((parsed.0, parsed.1), (1, 3));
    assert_eq!(parsed.4.get(0), Some("1"));
    assert_eq!(parsed.4.get(1), None);
    assert_eq!(parsed.4.get(2), Some("2"));

    let parsed = parse_xlsx_sheet_xml(
        &wrap(r#"<row r="1"><c r="A1" t="inlineStr"><is/></c><c r="B2"><v>5</v></c></row>"#),
        &shared,
        1_000_000,
        1_000_000,
    )
    .unwrap()
    .unwrap();
    assert_eq!((parsed.0, parsed.1), (2, 2));
    assert_eq!(parsed.4.get(0), None);
    assert_eq!(parsed.4.get(3), Some("5"));

    assert!(
        parse_xlsx_sheet_xml(
            &wrap(r#"<row r="1"><c r="A1" t="inlineStr"><is><t>a&bogus;b</t></is></c></row>"#),
            &shared,
            1_000_000,
            1_000_000,
        )
        .is_none()
    );
    assert!(
        parse_xlsx_sheet_xml(
            &wrap(r#"<row r="1"><c r="A1" t="inlineStr"><is><t>a_x000D_b</t></is></c></row>"#),
            &shared,
            1_000_000,
            1_000_000,
        )
        .is_none()
    );
    assert!(
        parse_xlsx_sheet_xml(
            &wrap(r#"<row r="1"><c r="A1" t="s"><v>+1</v></c></row>"#),
            &shared,
            1_000_000,
            1_000_000,
        )
        .is_none()
    );
    assert!(matches!(
        parse_xlsx_sheet_xml(
            &wrap(r#"<row r="1"><c r="A1"><v>12345</v></c></row>"#),
            &shared,
            1_000_000,
            2,
        ),
        Some(Err(()))
    ));
}

#[test]
fn xlsx_metadata_tracks_implicit_cell_positions() {
    let sheet = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c><v>1</v></c></row><row r="5"><c><v>2</v></c><c><v>3</v></c></row></sheetData></worksheet>"#;
    let bytes = xlsx_bytes(sheet, None);
    let package = Package::new(&bytes).unwrap();
    let metadata = read_xlsx_metadata(&package).unwrap();
    assert_eq!(
        metadata.sheets.get("Sheet1").unwrap().used_range,
        Some((0, 4, 0, 1))
    );
}

#[test]
fn workbook_compares_absolute_origins_and_offset_formulas() {
    let sheet = |cell: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2">{cell}</row></sheetData></worksheet>"#
        )
    };
    let left = xlsx_bytes(&sheet(r#"<c r="B2"><v>1</v></c>"#), None);
    let right = xlsx_bytes(&sheet(r#"<c r="C2"><v>1</v></c>"#), None);
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    assert!(
        diff.sheets[0]
            .cells
            .iter()
            .any(|cell| cell.column == "B2" || cell.column == "C2"),
        "{:?}",
        diff.sheets[0].cells
    );

    let right = xlsx_bytes(&sheet(r#"<c r="B2"><v>2</v></c>"#), None);
    let diff = compare_workbooks(&left, &right, "xlsx", 100, false, &[]).unwrap();
    assert_eq!(diff.sheets[0].cells.len(), 1);
    assert_eq!(diff.sheets[0].cells[0].column, "B2");

    let left_formula = xlsx_bytes(&sheet(r#"<c r="B2"><f>1+2</f><v>3</v></c>"#), None);
    let right_formula = xlsx_bytes(&sheet(r#"<c r="B2"><f>2+2</f><v>3</v></c>"#), None);
    let diff = compare_workbooks(&left_formula, &right_formula, "xlsx", 100, true, &[]).unwrap();
    assert_eq!(diff.sheets[0].cells.len(), 1);
    assert_eq!(diff.sheets[0].cells[0].column, "B2");
    assert_eq!(diff.sheets[0].cells[0].left_formula.as_deref(), Some("1+2"));
    assert_eq!(
        diff.sheets[0].cells[0].right_formula.as_deref(),
        Some("2+2")
    );
}
