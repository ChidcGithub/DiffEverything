use crate::diff::text::decode_text;
use crate::model::{CellChange, ColumnMove, RowChangeKind, TableDiff, TableRowChange};
use std::collections::{BTreeMap, BTreeSet};

struct ParsedTable {
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    column_index: BTreeMap<String, usize>,
    delimiter: u8,
    input_truncated: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TableCompareOptions<'a> {
    pub key_column: Option<&'a str>,
    pub ignore_columns: &'a [String],
    pub numeric_tolerance: f64,
}

pub fn compare_tables(
    left: &[u8],
    right: &[u8],
    format: &str,
    key_column: Option<&str>,
    max_rows: usize,
) -> std::result::Result<TableDiff, String> {
    compare_tables_with_options(
        left,
        right,
        format,
        &TableCompareOptions {
            key_column,
            ..TableCompareOptions::default()
        },
        max_rows,
    )
}

pub fn compare_tables_with_options(
    left: &[u8],
    right: &[u8],
    format: &str,
    options: &TableCompareOptions<'_>,
    max_rows: usize,
) -> std::result::Result<TableDiff, String> {
    let input_row_limit = max_rows.saturating_mul(64).max(10_000);
    let left_table = parse_table(left, format, input_row_limit)?;
    let right_table = parse_table(right, format, input_row_limit)?;
    let ignored: BTreeSet<&str> = options
        .ignore_columns
        .iter()
        .map(|column| column.trim())
        .filter(|column| !column.is_empty())
        .collect();

    let left_headers: BTreeSet<&String> = left_table.headers.iter().collect();
    let right_headers: BTreeSet<&String> = right_table.headers.iter().collect();
    let columns_added: Vec<String> = right_headers
        .difference(&left_headers)
        .filter(|header| !ignored.contains(header.as_str()))
        .map(|header| (*header).clone())
        .collect();
    let columns_removed: Vec<String> = left_headers
        .difference(&right_headers)
        .filter(|header| !ignored.contains(header.as_str()))
        .map(|header| (*header).clone())
        .collect();
    let common_columns: Vec<String> = left_table
        .headers
        .iter()
        .filter(|header| {
            right_table.column_index.contains_key(*header) && !ignored.contains(header.as_str())
        })
        .cloned()
        .collect();
    let columns_moved = detect_column_moves(&left_table.headers, &right_table.headers, &ignored);

    let mut rows = Vec::new();
    let mut truncated = false;
    let mut duplicate_keys = Vec::new();
    let (key_indexes, implicit_key) = if let Some(key) = options.key_column {
        (
            left_table
                .column_index
                .get(key)
                .zip(right_table.column_index.get(key)),
            None,
        )
    } else {
        let implicit = detect_implicit_key(&left_table, &right_table, &ignored);
        let indexes = implicit.as_ref().and_then(|key| {
            left_table
                .column_index
                .get(key)
                .zip(right_table.column_index.get(key))
        });
        (indexes, implicit)
    };

    if let Some((left_key_index, right_key_index)) = key_indexes {
        // Keep every occurrence instead of letting a duplicate key overwrite
        // the previous row. Occurrences are paired by position and reported
        // with a `#n` suffix when there is more than one.
        let mut left_rows: BTreeMap<String, Vec<&Vec<String>>> = BTreeMap::new();
        let mut right_rows: BTreeMap<String, Vec<&Vec<String>>> = BTreeMap::new();
        for (index, row) in left_table.rows.iter().enumerate() {
            let key = row_key(row, *left_key_index, index);
            left_rows.entry(key).or_default().push(row);
        }
        for (index, row) in right_table.rows.iter().enumerate() {
            let key = row_key(row, *right_key_index, index);
            right_rows.entry(key).or_default().push(row);
        }
        let keys: BTreeSet<&String> = left_rows.keys().chain(right_rows.keys()).collect();
        for key in keys {
            let left_group = left_rows.get(key).map(Vec::as_slice).unwrap_or(&[]);
            let right_group = right_rows.get(key).map(Vec::as_slice).unwrap_or(&[]);
            if left_group.len() > 1 || right_group.len() > 1 {
                duplicate_keys.push(key.clone());
            }
            let occurrences = left_group.len().max(right_group.len());
            for occurrence in 0..occurrences {
                let display_key = if occurrence == 0 {
                    key.clone()
                } else {
                    format!("{key}#{}", occurrence + 1)
                };
                match (
                    left_group.get(occurrence).copied(),
                    right_group.get(occurrence).copied(),
                ) {
                    (Some(left_row), Some(right_row)) => {
                        let cells = changed_cells(
                            left_row,
                            right_row,
                            &common_columns,
                            &left_table.column_index,
                            &right_table.column_index,
                            options.numeric_tolerance,
                        );
                        if !cells.is_empty() {
                            push_row(
                                &mut rows,
                                &mut truncated,
                                max_rows,
                                TableRowChange {
                                    key: display_key,
                                    kind: RowChangeKind::Changed,
                                    cells,
                                },
                            );
                        }
                    }
                    (Some(left_row), None) => push_row(
                        &mut rows,
                        &mut truncated,
                        max_rows,
                        TableRowChange {
                            key: display_key,
                            kind: RowChangeKind::Removed,
                            cells: row_cells(left_row, &left_table.headers, true, &ignored),
                        },
                    ),
                    (None, Some(right_row)) => push_row(
                        &mut rows,
                        &mut truncated,
                        max_rows,
                        TableRowChange {
                            key: display_key,
                            kind: RowChangeKind::Added,
                            cells: row_cells(right_row, &right_table.headers, false, &ignored),
                        },
                    ),
                    (None, None) => {}
                }
            }
        }
    } else {
        compare_unaligned_rows(
            &left_table,
            &right_table,
            &common_columns,
            &ignored,
            options.numeric_tolerance,
            max_rows,
            &mut rows,
            &mut truncated,
        );
    }

    Ok(TableDiff {
        format: format.to_string(),
        delimiter: left_table.delimiter as char,
        left_rows: left_table.rows.len(),
        right_rows: right_table.rows.len(),
        columns_added,
        columns_removed,
        columns_moved,
        implicit_key,
        rows,
        duplicate_keys,
        truncated,
        input_truncated: left_table.input_truncated || right_table.input_truncated,
        key_missing: options.key_column.is_some() && key_indexes.is_none(),
    })
}

fn detect_implicit_key(
    left: &ParsedTable,
    right: &ParsedTable,
    ignored: &BTreeSet<&str>,
) -> Option<String> {
    if left.rows.is_empty() || right.rows.is_empty() {
        return None;
    }
    left.headers
        .iter()
        .filter(|header| {
            right.column_index.contains_key(*header) && !ignored.contains(header.as_str())
        })
        .find(|header| {
            let Some(left_index) = left.column_index.get(*header) else {
                return false;
            };
            let Some(right_index) = right.column_index.get(*header) else {
                return false;
            };
            unique_column(left, *left_index) && unique_column(right, *right_index)
        })
        .cloned()
}

fn unique_column(table: &ParsedTable, index: usize) -> bool {
    let mut seen = BTreeSet::new();
    table.rows.iter().all(|row| {
        let value = row.get(index).map(|value| value.trim()).unwrap_or("");
        !value.is_empty() && seen.insert(value.to_string())
    })
}

fn detect_column_moves(
    left_headers: &[String],
    right_headers: &[String],
    ignored: &BTreeSet<&str>,
) -> Vec<ColumnMove> {
    let right_set: BTreeSet<&str> = right_headers.iter().map(String::as_str).collect();
    let left_set: BTreeSet<&str> = left_headers.iter().map(String::as_str).collect();
    let common_left: Vec<String> = left_headers
        .iter()
        .filter(|header| right_set.contains(header.as_str()) && !ignored.contains(header.as_str()))
        .cloned()
        .collect();
    let common_right: Vec<String> = right_headers
        .iter()
        .filter(|header| left_set.contains(header.as_str()) && !ignored.contains(header.as_str()))
        .cloned()
        .collect();
    if common_left == common_right {
        return Vec::new();
    }
    let Some(kept_names) = lcs_names(&common_left, &common_right) else {
        return Vec::new();
    };
    let kept: BTreeSet<&str> = kept_names.iter().map(String::as_str).collect();
    let left_positions: BTreeMap<&str, usize> = left_headers
        .iter()
        .enumerate()
        .map(|(index, header)| (header.as_str(), index + 1))
        .collect();
    let right_positions: BTreeMap<&str, usize> = right_headers
        .iter()
        .enumerate()
        .map(|(index, header)| (header.as_str(), index + 1))
        .collect();
    common_left
        .iter()
        .filter(|header| !kept.contains(header.as_str()))
        .filter_map(|header| {
            Some(ColumnMove {
                name: header.clone(),
                left_index: *left_positions.get(header.as_str())?,
                right_index: *right_positions.get(header.as_str())?,
            })
        })
        .collect()
}

fn lcs_names(left: &[String], right: &[String]) -> Option<Vec<String>> {
    // Column counts are attacker-controlled and have no explicit limit.
    // Skip move detection rather than allocating a quadratic table for a
    // pathological header row.
    if left.len().saturating_mul(right.len()) > 4_000_000 {
        return None;
    }
    let mut table = vec![vec![0usize; right.len() + 1]; left.len() + 1];
    for left_index in (0..left.len()).rev() {
        for right_index in (0..right.len()).rev() {
            table[left_index][right_index] = if left[left_index] == right[right_index] {
                table[left_index + 1][right_index + 1] + 1
            } else {
                table[left_index + 1][right_index].max(table[left_index][right_index + 1])
            };
        }
    }
    let mut kept = Vec::new();
    let (mut left_index, mut right_index) = (0, 0);
    while left_index < left.len() && right_index < right.len() {
        if left[left_index] == right[right_index] {
            kept.push(left[left_index].clone());
            left_index += 1;
            right_index += 1;
        } else if table[left_index + 1][right_index] >= table[left_index][right_index + 1] {
            left_index += 1;
        } else {
            right_index += 1;
        }
    }
    Some(kept)
}

#[allow(clippy::too_many_arguments)]
fn compare_unaligned_rows(
    left_table: &ParsedTable,
    right_table: &ParsedTable,
    common_columns: &[String],
    ignored: &BTreeSet<&str>,
    tolerance: f64,
    max_rows: usize,
    rows: &mut Vec<TableRowChange>,
    truncated: &mut bool,
) {
    // Signatures describe only the compared cells (common non-ignored columns
    // and unnamed trailing fields) in a canonical column order, with
    // length-prefixed fields so cell contents cannot forge a boundary.
    let extra_start = left_table
        .column_index
        .len()
        .max(right_table.column_index.len());
    let left_signatures: Vec<String> = left_table
        .rows
        .iter()
        .map(|row| row_signature(row, common_columns, &left_table.column_index, extra_start))
        .collect();
    let right_signatures: Vec<String> = right_table
        .rows
        .iter()
        .map(|row| row_signature(row, common_columns, &right_table.column_index, extra_start))
        .collect();
    if left_signatures.len().saturating_mul(right_signatures.len()) > 4_000_000 {
        compare_rows_positionally(
            left_table,
            right_table,
            common_columns,
            ignored,
            tolerance,
            max_rows,
            rows,
            truncated,
        );
        return;
    }
    let mut table = vec![vec![0u32; right_signatures.len() + 1]; left_signatures.len() + 1];
    for left_index in (0..left_signatures.len()).rev() {
        for right_index in (0..right_signatures.len()).rev() {
            table[left_index][right_index] =
                if left_signatures[left_index] == right_signatures[right_index] {
                    table[left_index + 1][right_index + 1] + 1
                } else {
                    table[left_index + 1][right_index].max(table[left_index][right_index + 1])
                };
        }
    }
    let mut left_match = vec![None; left_signatures.len()];
    let mut right_match = vec![None; right_signatures.len()];
    let mut moved = BTreeSet::new();
    let (mut left_index, mut right_index) = (0, 0);
    while left_index < left_signatures.len() && right_index < right_signatures.len() {
        if left_signatures[left_index] == right_signatures[right_index] {
            left_match[left_index] = Some(right_index);
            right_match[right_index] = Some(left_index);
            left_index += 1;
            right_index += 1;
        } else if table[left_index + 1][right_index] >= table[left_index][right_index + 1] {
            left_index += 1;
        } else {
            right_index += 1;
        }
    }
    for candidate in 0..left_signatures.len() {
        if left_match[candidate].is_some() {
            continue;
        }
        if let Some(target) = (0..right_signatures.len()).find(|target| {
            right_match[*target].is_none()
                && right_signatures[*target] == left_signatures[candidate]
        }) {
            left_match[candidate] = Some(target);
            right_match[target] = Some(candidate);
            moved.insert(candidate);
        }
    }
    let mut unmatched_left: Vec<usize> = (0..left_signatures.len())
        .filter(|index| left_match[*index].is_none())
        .collect();
    let mut unmatched_right: Vec<usize> = (0..right_signatures.len())
        .filter(|index| right_match[*index].is_none())
        .collect();
    // Exact LCS/move alignment leaves truly inserted, removed or modified rows.
    // Pair the most similar leftover rows first so inserting one row no longer
    // shifts every following modified row into a misleading comparison.
    const MAX_SIMILARITY_PAIRS: usize = 250_000;
    const MAX_SIMILARITY_WORK: usize = 4_000_000;
    let pair_count = unmatched_left.len().saturating_mul(unmatched_right.len());
    let compared_columns = common_columns.len().max(1);
    if pair_count > 0
        && pair_count <= MAX_SIMILARITY_PAIRS
        && pair_count.saturating_mul(compared_columns) <= MAX_SIMILARITY_WORK
    {
        let mut candidates = Vec::new();
        for &left_row in &unmatched_left {
            for &right_row in &unmatched_right {
                let score = row_similarity(
                    &left_table.rows[left_row],
                    &right_table.rows[right_row],
                    common_columns,
                    &left_table.column_index,
                    &right_table.column_index,
                    tolerance,
                );
                if score > 0 {
                    candidates.push((score, left_row, right_row));
                }
            }
        }
        candidates.sort_unstable_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        for (_, left_row, right_row) in candidates {
            if left_match[left_row].is_none() && right_match[right_row].is_none() {
                left_match[left_row] = Some(right_row);
                right_match[right_row] = Some(left_row);
            }
        }
        unmatched_left.retain(|index| left_match[*index].is_none());
        unmatched_right.retain(|index| right_match[*index].is_none());
    }
    for (left_row, right_row) in unmatched_left.iter().zip(unmatched_right.iter()) {
        left_match[*left_row] = Some(*right_row);
        right_match[*right_row] = Some(*left_row);
    }

    for (right_row, matched) in right_match.iter().enumerate() {
        let Some(left_row) = matched else {
            push_row(
                rows,
                truncated,
                max_rows,
                TableRowChange {
                    key: format!("row {}", right_row + 1),
                    kind: RowChangeKind::Added,
                    cells: row_cells(
                        &right_table.rows[right_row],
                        &right_table.headers,
                        false,
                        ignored,
                    ),
                },
            );
            continue;
        };
        let left_row = *left_row;
        if moved.contains(&left_row) {
            push_row(
                rows,
                truncated,
                max_rows,
                TableRowChange {
                    key: format!("row {}", right_row + 1),
                    kind: RowChangeKind::Moved,
                    cells: Vec::new(),
                },
            );
            continue;
        }
        let cells = changed_cells(
            &left_table.rows[left_row],
            &right_table.rows[right_row],
            common_columns,
            &left_table.column_index,
            &right_table.column_index,
            tolerance,
        );
        if !cells.is_empty() {
            push_row(
                rows,
                truncated,
                max_rows,
                TableRowChange {
                    key: format!("row {}", right_row + 1),
                    kind: RowChangeKind::Changed,
                    cells,
                },
            );
        }
    }
    for (left_row, matched) in left_match.iter().enumerate() {
        if matched.is_none() {
            push_row(
                rows,
                truncated,
                max_rows,
                TableRowChange {
                    key: format!("row {}", left_row + 1),
                    kind: RowChangeKind::Removed,
                    cells: row_cells(
                        &left_table.rows[left_row],
                        &left_table.headers,
                        true,
                        ignored,
                    ),
                },
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compare_rows_positionally(
    left_table: &ParsedTable,
    right_table: &ParsedTable,
    common_columns: &[String],
    ignored: &BTreeSet<&str>,
    tolerance: f64,
    max_rows: usize,
    rows: &mut Vec<TableRowChange>,
    truncated: &mut bool,
) {
    for index in 0..left_table.rows.len().max(right_table.rows.len()) {
        match (left_table.rows.get(index), right_table.rows.get(index)) {
            (Some(left_row), Some(right_row)) => {
                let cells = changed_cells(
                    left_row,
                    right_row,
                    common_columns,
                    &left_table.column_index,
                    &right_table.column_index,
                    tolerance,
                );
                if !cells.is_empty() {
                    push_row(
                        rows,
                        truncated,
                        max_rows,
                        TableRowChange {
                            key: format!("row {}", index + 1),
                            kind: RowChangeKind::Changed,
                            cells,
                        },
                    );
                }
            }
            (Some(left_row), None) => push_row(
                rows,
                truncated,
                max_rows,
                TableRowChange {
                    key: format!("row {}", index + 1),
                    kind: RowChangeKind::Removed,
                    cells: row_cells(left_row, &left_table.headers, true, ignored),
                },
            ),
            (None, Some(right_row)) => push_row(
                rows,
                truncated,
                max_rows,
                TableRowChange {
                    key: format!("row {}", index + 1),
                    kind: RowChangeKind::Added,
                    cells: row_cells(right_row, &right_table.headers, false, ignored),
                },
            ),
            (None, None) => {}
        }
    }
}

fn row_signature(
    row: &[String],
    columns: &[String],
    index: &BTreeMap<String, usize>,
    extra_start: usize,
) -> String {
    let mut signature = String::new();
    for column in columns {
        let value = index
            .get(column)
            .and_then(|position| row.get(*position))
            .map(String::as_str)
            .unwrap_or("");
        push_signature_field(&mut signature, value);
    }
    // Trailing empty extra fields compare equal to missing fields; normalize
    // them away so both shapes share a signature.
    let start = extra_start.min(row.len());
    let extra_end = row[start..]
        .iter()
        .rposition(|value| !value.is_empty())
        .map(|offset| start + offset + 1)
        .unwrap_or(start);
    for value in &row[start..extra_end] {
        push_signature_field(&mut signature, value);
    }
    signature
}

fn push_signature_field(signature: &mut String, value: &str) {
    signature.push_str(&value.len().to_string());
    signature.push(':');
    signature.push_str(value);
}

fn row_similarity(
    left_row: &[String],
    right_row: &[String],
    columns: &[String],
    left_index: &BTreeMap<String, usize>,
    right_index: &BTreeMap<String, usize>,
    tolerance: f64,
) -> usize {
    let mut equal = 0;
    for column in columns {
        let left_value = left_index
            .get(column)
            .and_then(|index| left_row.get(*index))
            .map(String::as_str)
            .unwrap_or("");
        let right_value = right_index
            .get(column)
            .and_then(|index| right_row.get(*index))
            .map(String::as_str)
            .unwrap_or("");
        if values_equal(left_value, right_value, tolerance) {
            equal += 1;
        }
    }
    let extra_start = left_index.len().max(right_index.len());
    let extra_end = left_row.len().max(right_row.len());
    for index in extra_start..extra_end {
        let left_value = left_row.get(index).map(String::as_str).unwrap_or("");
        let right_value = right_row.get(index).map(String::as_str).unwrap_or("");
        if values_equal(left_value, right_value, tolerance) {
            equal += 1;
        }
    }
    equal
}

fn push_row(
    rows: &mut Vec<TableRowChange>,
    truncated: &mut bool,
    max_rows: usize,
    row: TableRowChange,
) {
    if rows.len() < max_rows {
        rows.push(row);
    } else {
        *truncated = true;
    }
}

fn row_key(row: &[String], index: usize, fallback: usize) -> String {
    row.get(index)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("row {}", fallback + 1))
}

fn changed_cells(
    left_row: &[String],
    right_row: &[String],
    columns: &[String],
    left_index: &BTreeMap<String, usize>,
    right_index: &BTreeMap<String, usize>,
    tolerance: f64,
) -> Vec<CellChange> {
    let mut cells = Vec::new();
    // CSV rows may contain more fields than the header. Those fields have no
    // column name but they are still data: dropping them made `1,2,3` compare
    // equal to `1,2` (and even to `1,2,4`). Fields beyond both header widths
    // are positionally comparable even when the headers themselves differ in
    // width because of an added or removed column.
    let extra_start = left_index.len().max(right_index.len());
    let extra = left_row.len().max(right_row.len());
    for index in extra_start..extra {
        let left_value = left_row.get(index).cloned().unwrap_or_default();
        let right_value = right_row.get(index).cloned().unwrap_or_default();
        if !values_equal(&left_value, &right_value, tolerance) {
            cells.push(CellChange {
                column: format!("column {}", index + 1),
                left: Some(left_value),
                right: Some(right_value),
                left_formula: None,
                right_formula: None,
            });
        }
    }
    for column in columns {
        let left_value = left_index
            .get(column)
            .and_then(|index| left_row.get(*index))
            .cloned()
            .unwrap_or_default();
        let right_value = right_index
            .get(column)
            .and_then(|index| right_row.get(*index))
            .cloned()
            .unwrap_or_default();
        if !values_equal(&left_value, &right_value, tolerance) {
            cells.push(CellChange {
                column: column.clone(),
                left: Some(left_value),
                right: Some(right_value),
                left_formula: None,
                right_formula: None,
            });
        }
    }
    cells
}

fn values_equal(left: &str, right: &str, tolerance: f64) -> bool {
    if left == right {
        return true;
    }
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return false;
    }
    match (left.trim().parse::<f64>(), right.trim().parse::<f64>()) {
        (Ok(left), Ok(right)) => left == right || (left - right).abs() <= tolerance,
        _ => false,
    }
}

fn row_cells(
    row: &[String],
    headers: &[String],
    left: bool,
    ignored: &BTreeSet<&str>,
) -> Vec<CellChange> {
    let mut cells: Vec<CellChange> = headers
        .iter()
        .enumerate()
        .filter(|(_, header)| !ignored.contains(header.as_str()))
        .filter_map(|(index, header)| {
            let value = row.get(index)?.clone();
            Some(CellChange {
                column: header.clone(),
                left: left.then(|| value.clone()),
                right: (!left).then_some(value),
                left_formula: None,
                right_formula: None,
            })
        })
        .collect();
    // Keep fields that have no header in one-sided row reports as well.
    for (offset, value) in row.iter().skip(headers.len()).enumerate() {
        let index = headers.len() + offset;
        cells.push(CellChange {
            column: format!("column {}", index + 1),
            left: left.then(|| value.clone()),
            right: (!left).then_some(value.clone()),
            left_formula: None,
            right_formula: None,
        });
    }
    cells
}

fn parse_table(
    bytes: &[u8],
    format: &str,
    max_input_rows: usize,
) -> std::result::Result<ParsedTable, String> {
    // Decode BOM/UTF-16/legacy encodings before handing the bytes to the CSV
    // reader; otherwise a GBK or UTF-16 file becomes invalid UTF-8 noise and
    // an UTF-8 BOM sticks to the first header.
    let decoded = decode_text(bytes);
    let delimiter = detect_delimiter(decoded.text.as_bytes(), format);
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .from_reader(decoded.text.as_bytes());

    let raw_headers = reader.headers().map_err(|error| error.to_string())?;
    let headers = unique_headers(
        raw_headers
            .iter()
            .map(|header| header.trim().to_string())
            .collect(),
    );
    let column_index: BTreeMap<String, usize> = headers
        .iter()
        .enumerate()
        .map(|(index, header)| (header.clone(), index))
        .collect();

    let mut rows = Vec::new();
    let mut input_truncated = false;
    for record in reader.records() {
        let record = record.map_err(|error| error.to_string())?;
        if rows.len() >= max_input_rows {
            input_truncated = true;
            break;
        }
        rows.push(record.iter().map(|value| value.to_string()).collect());
    }

    Ok(ParsedTable {
        headers,
        rows,
        column_index,
        delimiter,
        input_truncated,
    })
}

fn unique_headers(headers: Vec<String>) -> Vec<String> {
    // Generated duplicate names must not collide with a real header that
    // appears later (`a,a,a #2` used to produce two columns named `a #2`,
    // hiding the middle column from every comparison).
    let reserved: BTreeSet<String> = headers.iter().cloned().collect();
    let mut used = BTreeSet::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    headers
        .into_iter()
        .enumerate()
        .map(|(index, header)| {
            let base = if header.is_empty() {
                format!("column {}", index + 1)
            } else {
                header
            };
            let count = seen.entry(base.clone()).or_insert(0);
            *count += 1;
            let candidate = if *count == 1 && !used.contains(&base) {
                base
            } else {
                let mut suffix = *count;
                loop {
                    let candidate = format!("{base} #{suffix}");
                    if !used.contains(&candidate) && !reserved.contains(&candidate) {
                        break candidate;
                    }
                    suffix += 1;
                }
            };
            used.insert(candidate.clone());
            candidate
        })
        .collect()
}

fn detect_delimiter(bytes: &[u8], format: &str) -> u8 {
    if format.eq_ignore_ascii_case("tsv") {
        return b'\t';
    }
    const CANDIDATES: [u8; 4] = *b",\t;|";
    let mut counts = [0usize; CANDIDATES.len()];
    let mut field_start = true;
    let mut in_quotes = false;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_quotes {
            if byte == b'"' {
                if bytes.get(index + 1) == Some(&b'"') {
                    index += 2;
                    continue;
                }
                in_quotes = false;
            }
            index += 1;
            continue;
        }
        if field_start && byte == b'"' {
            in_quotes = true;
            field_start = false;
            index += 1;
            continue;
        }
        if byte == b'\n' || byte == b'\r' {
            break;
        }
        if let Some(position) = CANDIDATES.iter().position(|candidate| *candidate == byte) {
            counts[position] += 1;
            field_start = true;
        } else {
            field_start = false;
        }
        index += 1;
    }
    let mut best = b',';
    let mut best_count = 0;
    for (candidate, count) in CANDIDATES.into_iter().zip(counts) {
        if count > best_count {
            best_count = count;
            best = candidate;
        }
    }
    best
}

#[cfg(test)]
#[path = "../../tests/unit/diff/table.rs"]
mod tests;
