use crate::diff::package::Package;
use crate::engine::ResourceBudget;
use crate::model::{CellChange, FieldChange, SheetDiff, SheetMove, SheetRename, WorkbookDiff};
use calamine::{Data, DataRef, Reader, ReaderRef, SheetVisible, open_workbook_auto_from_rs};
use quick_xml::events::Event;
use quick_xml::{Reader as XmlReader, XmlVersion};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[allow(clippy::too_many_arguments)]
pub fn compare_workbooks_with_budget(
    left: &[u8],
    right: &[u8],
    format: &str,
    max_cells: usize,
    compare_formulas: bool,
    ignore_columns: &[String],
    budget: Arc<ResourceBudget>,
    max_entry_bytes: u64,
) -> std::result::Result<WorkbookDiff, String> {
    let parse_side = |bytes: &[u8]| -> std::result::Result<_, String> {
        let package = match Package::with_limits(bytes, Some(budget.clone()), max_entry_bytes) {
            Ok(package) => Some(package),
            Err(error) => {
                if format == "xlsx" {
                    return Err(error);
                }
                None
            }
        };
        let meta = if format == "xlsx" {
            match package.as_ref() {
                Some(package) => {
                    if package.contains("xl/sharedStrings.xml")
                        && !package.charge_declared_entry("xl/sharedStrings.xml")?
                    {
                        return Err(
                            "expanded-bytes budget exhausted while reserving XLSX shared strings"
                                .to_string(),
                        );
                    }
                    Some(read_xlsx_metadata(package)?)
                }
                None => None,
            }
        } else {
            None
        };
        let fast_result = if format == "xlsx" {
            match (package.as_ref(), meta.as_ref()) {
                (Some(package), Some(metadata)) => {
                    read_xlsx_workbook_fast(package, metadata, max_cells, max_entry_bytes)?
                }
                _ => None,
            }
        } else {
            None
        };
        let (book, input_truncated) = if let Some(result) = fast_result {
            result
        } else {
            read_workbook(
                bytes,
                max_cells,
                meta.as_ref(),
                compare_formulas,
                max_entry_bytes,
            )?
        };
        Ok((book, meta, input_truncated))
    };
    let (left_side, right_side) = crate::parallel::join(|| parse_side(left), || parse_side(right));
    let (mut left_book, left_meta, left_input_truncated) = left_side?;
    let (mut right_book, right_meta, right_input_truncated) = right_side?;
    let ignored_columns: BTreeSet<String> = ignore_columns
        .iter()
        .map(|column| column.trim().to_ascii_uppercase())
        .filter(|column| !column.is_empty())
        .collect();
    let defined_names = compare_defined_names(left_meta.as_ref(), right_meta.as_ref());

    let left_names = left_book.names();
    let right_names = right_book.names();
    let left_set: BTreeSet<&str> = left_names.iter().map(String::as_str).collect();
    let right_set: BTreeSet<&str> = right_names.iter().map(String::as_str).collect();
    let mut sheets_added: Vec<String> = right_names
        .iter()
        .filter(|name| !left_set.contains(name.as_str()))
        .cloned()
        .collect();
    let mut sheets_removed: Vec<String> = left_names
        .iter()
        .filter(|name| !right_set.contains(name.as_str()))
        .cloned()
        .collect();
    let mut sheets_renamed = Vec::new();
    let mut rename_candidates = Vec::new();
    let mut claimed_added = BTreeSet::new();
    // Rename fingerprints include formulas even when formulas are not being
    // compared, so reload them only for the rare workbook that both adds and
    // removes sheets. Ordinary comparisons skip the second formula parse.
    if !compare_formulas && !sheets_removed.is_empty() && !sheets_added.is_empty() {
        left_book = read_workbook(left, max_cells, left_meta.as_ref(), true, max_entry_bytes)?.0;
        right_book = read_workbook(right, max_cells, right_meta.as_ref(), true, max_entry_bytes)?.0;
    }
    for removed in &sheets_removed {
        let Some(left_sheet) = left_book.sheet(removed) else {
            continue;
        };
        let fingerprint = left_sheet.fingerprint();
        if let Some(added) = sheets_added.iter().find(|added| {
            !claimed_added.contains(*added)
                && right_book
                    .sheet(added)
                    .is_some_and(|right_sheet| right_sheet.fingerprint() == fingerprint)
        }) {
            claimed_added.insert(added.to_string());
            rename_candidates.push((removed.clone(), added.to_string()));
        }
    }
    for (from, to) in rename_candidates {
        sheets_removed.retain(|name| name != &from);
        sheets_added.retain(|name| name != &to);
        sheets_renamed.push(SheetRename { from, to });
    }
    let common_left: Vec<String> = left_names
        .iter()
        .filter(|name| right_set.contains(name.as_str()))
        .cloned()
        .collect();
    let common_right: Vec<String> = right_names
        .iter()
        .filter(|name| left_set.contains(name.as_str()))
        .cloned()
        .collect();
    let sheets_moved = detect_sheet_moves(&left_names, &right_names, &common_left, &common_right);

    let mut sheets = Vec::new();
    let mut truncated = left_input_truncated || right_input_truncated;
    let mut remaining_cells = max_cells;
    for name in &common_left {
        let (Some(left_sheet), Some(right_sheet)) = (left_book.sheet(name), right_book.sheet(name))
        else {
            continue;
        };
        let (cells, rows_moved, columns_moved, sheet_truncated) = compare_sheet_cells(
            left_sheet,
            right_sheet,
            compare_formulas,
            remaining_cells,
            &ignored_columns,
        );
        remaining_cells = remaining_cells.saturating_sub(cells.len());
        truncated |= sheet_truncated;
        let left_sheet_meta = left_meta
            .as_ref()
            .and_then(|meta| meta.sheets.get(name))
            .cloned()
            .unwrap_or_default();
        let right_sheet_meta = right_meta
            .as_ref()
            .and_then(|meta| meta.sheets.get(name))
            .cloned()
            .unwrap_or_default();
        let (merges_added, merges_removed) =
            set_difference(&left_sheet_meta.merges, &right_sheet_meta.merges);
        let (drawings_added, drawings_removed) =
            set_difference(&left_sheet_meta.drawings, &right_sheet_meta.drawings);
        let hidden_dimensions =
            compare_hidden_dimensions(name, &left_sheet_meta, &right_sheet_meta);
        let chart_changes =
            compare_chart_hashes(name, &left_sheet_meta.charts, &right_sheet_meta.charts);
        let (conditional_formats_added, conditional_formats_removed) = set_difference(
            &left_sheet_meta.conditional_formats,
            &right_sheet_meta.conditional_formats,
        );

        sheets.push(SheetDiff {
            name: name.clone(),
            left_rows: left_sheet.rows,
            left_columns: left_sheet.columns,
            right_rows: right_sheet.rows,
            right_columns: right_sheet.columns,
            left_hidden: left_sheet.hidden,
            right_hidden: right_sheet.hidden,
            rows_moved,
            columns_moved,
            merges_added,
            merges_removed,
            hidden_dimensions,
            drawings_added,
            drawings_removed,
            chart_changes,
            conditional_formats_added,
            conditional_formats_removed,
            cells,
            truncated: sheet_truncated,
        });
    }

    Ok(WorkbookDiff {
        format: format.to_string(),
        sheets_added,
        sheets_removed,
        sheets_moved,
        sheets_renamed,
        defined_names,
        sheets,
        truncated,
        input_truncated: left_input_truncated || right_input_truncated,
    })
}

/// A name is reported as moved when it is not part of the longest common
/// subsequence of the two workbook orders. Insertions and removals are
/// already reported separately, so only common sheets reach this check.
fn detect_sheet_moves(
    left_names: &[String],
    right_names: &[String],
    common_left: &[String],
    common_right: &[String],
) -> Vec<SheetMove> {
    if common_left == common_right {
        return Vec::new();
    }
    let left_positions: BTreeMap<&str, usize> = left_names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index + 1))
        .collect();
    let right_positions: BTreeMap<&str, usize> = right_names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index + 1))
        .collect();
    let kept_names = lcs_names(common_left, common_right);
    let kept: BTreeSet<&str> = kept_names.iter().map(String::as_str).collect();
    common_left
        .iter()
        .filter(|name| !kept.contains(name.as_str()))
        .filter_map(|name| {
            Some(SheetMove {
                name: name.clone(),
                left_index: *left_positions.get(name.as_str())?,
                right_index: *right_positions.get(name.as_str())?,
            })
        })
        .collect()
}

fn lcs_names(left: &[String], right: &[String]) -> Vec<String> {
    if left.len().saturating_mul(right.len()) > 4_000_000 {
        return Vec::new();
    }
    let width = right.len() + 1;
    let mut table = vec![0usize; (left.len() + 1).saturating_mul(width)];
    for left_index in (0..left.len()).rev() {
        for right_index in (0..right.len()).rev() {
            let index = left_index * width + right_index;
            table[index] = if left[left_index] == right[right_index] {
                table[(left_index + 1) * width + right_index + 1] + 1
            } else {
                table[(left_index + 1) * width + right_index]
                    .max(table[left_index * width + right_index + 1])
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
        } else if table[(left_index + 1) * width + right_index]
            >= table[left_index * width + right_index + 1]
        {
            left_index += 1;
        } else {
            right_index += 1;
        }
    }
    kept
}

type SheetSignature = u128;

const SIGNATURE_MIX_A: u64 = 0x9e37_79b9_7f4a_7c15;
const SIGNATURE_MIX_B: u64 = 0xbf58_476d_1ce4_e5b9;
const SIGNATURE_MIX_C: u64 = 0x94d0_49bb_1331_11eb;

fn mix_signature(mut value: u64) -> u64 {
    value ^= value >> 30;
    value = value.wrapping_mul(SIGNATURE_MIX_B);
    value ^= value >> 27;
    value = value.wrapping_mul(SIGNATURE_MIX_C);
    value ^ (value >> 31)
}

fn hash_signature_bytes(bytes: &[u8]) -> u128 {
    let mut first = 0xcbf2_9ce4_8422_2325u64;
    let mut second = SIGNATURE_MIX_A;
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        first = mix_signature(first ^ word);
        second = mix_signature(second.wrapping_add(word) ^ SIGNATURE_MIX_C);
    }
    let mut tail = [0u8; 8];
    tail[..remainder.len()].copy_from_slice(remainder);
    let word = u64::from_le_bytes(tail) ^ ((remainder.len() as u64) << 56);
    first = mix_signature(first ^ word);
    second = mix_signature(
        second.wrapping_add(word) ^ (bytes.len() as u64).wrapping_mul(SIGNATURE_MIX_A),
    );
    (u128::from(first) << 64) | u128::from(second)
}

fn combine_signature_field(
    signature: SheetSignature,
    length: usize,
    digest: SheetSignature,
) -> SheetSignature {
    let low = signature as u64;
    let high = (signature >> 64) as u64;
    let digest_low = digest as u64;
    let digest_high = (digest >> 64) as u64;
    let length = length as u64;
    let next_low = mix_signature(low ^ digest_low ^ length.wrapping_mul(SIGNATURE_MIX_A));
    let next_high = mix_signature(high ^ digest_high ^ length.rotate_left(29) ^ next_low);
    (u128::from(next_high) << 64) | u128::from(next_low)
}

fn align_signatures<T: PartialEq>(
    left: &[T],
    right: &[T],
) -> (Vec<Option<usize>>, Vec<Option<usize>>) {
    if left.len().saturating_mul(right.len()) > 4_000_000 {
        // Fall back to positional alignment for pathologically large sheets;
        // a quadratic LCS table here can allocate gigabytes.
        let common = left.len().min(right.len());
        let left_match = (0..left.len())
            .map(|index| (index < common).then_some(index))
            .collect();
        let right_match = (0..right.len())
            .map(|index| (index < common).then_some(index))
            .collect();
        return (left_match, right_match);
    }
    let width = right.len() + 1;
    let mut table = vec![0u32; (left.len() + 1).saturating_mul(width)];
    for left_index in (0..left.len()).rev() {
        for right_index in (0..right.len()).rev() {
            let index = left_index * width + right_index;
            table[index] = if left[left_index] == right[right_index] {
                table[(left_index + 1) * width + right_index + 1] + 1
            } else {
                table[(left_index + 1) * width + right_index]
                    .max(table[left_index * width + right_index + 1])
            };
        }
    }
    let mut left_match = vec![None; left.len()];
    let mut right_match = vec![None; right.len()];
    let (mut left_index, mut right_index) = (0, 0);
    while left_index < left.len() && right_index < right.len() {
        if left[left_index] == right[right_index] {
            left_match[left_index] = Some(right_index);
            right_match[right_index] = Some(left_index);
            left_index += 1;
            right_index += 1;
        } else if table[(left_index + 1) * width + right_index]
            >= table[left_index * width + right_index + 1]
        {
            left_index += 1;
        } else {
            right_index += 1;
        }
    }
    (left_match, right_match)
}

fn push_signature_field(signature: &mut SheetSignature, value: &str) {
    *signature = combine_signature_field(
        *signature,
        value.len(),
        hash_signature_bytes(value.as_bytes()),
    );
}

fn push_signature_cell_field(
    signature: &mut SheetSignature,
    digest: Option<(usize, SheetSignature)>,
) {
    *signature = match digest {
        Some((length, digest)) => combine_signature_field(*signature, length, digest),
        None => combine_signature_field(*signature, 0, 0),
    };
}

fn parse_ignored_columns(ignored: &BTreeSet<String>) -> BTreeSet<u32> {
    ignored
        .iter()
        .filter_map(|name| {
            let mut column = 0u32;
            let mut digits = 0usize;
            for byte in name.bytes() {
                if !byte.is_ascii_uppercase() {
                    return None;
                }
                column = column
                    .checked_mul(26)?
                    .checked_add(u32::from(byte - b'A') + 1)?;
                digits += 1;
            }
            (digits != 0).then(|| column - 1)
        })
        .collect()
}

fn compare_sheet_cells(
    left: &Sheet,
    right: &Sheet,
    compare_formulas: bool,
    max_cells: usize,
    ignored: &BTreeSet<String>,
) -> (
    Vec<CellChange>,
    Vec<crate::model::SheetRowMove>,
    Vec<crate::model::SheetColumnMove>,
    bool,
) {
    let ignored_columns = parse_ignored_columns(ignored);
    let mut left_signatures: Vec<SheetSignature> = Vec::with_capacity(left.rows as usize);
    let mut left_has_content = Vec::with_capacity(left.rows as usize);
    for row in 0..left.rows {
        let (signature, has_content) =
            sheet_row_signature_with(left, row, compare_formulas, &ignored_columns);
        left_signatures.push(signature);
        left_has_content.push(has_content);
    }
    let mut right_signatures: Vec<SheetSignature> = Vec::with_capacity(right.rows as usize);
    for row in 0..right.rows {
        let (signature, _) =
            sheet_row_signature_with(right, row, compare_formulas, &ignored_columns);
        right_signatures.push(signature);
    }
    if left_signatures.len().saturating_mul(right_signatures.len()) > 4_000_000 {
        let (cells, truncated) = compare_sheet_cells_positionally(
            left,
            right,
            compare_formulas,
            max_cells,
            &ignored_columns,
        );
        return (cells, Vec::new(), Vec::new(), truncated);
    }
    let (mut left_match, mut right_match) = align_signatures(&left_signatures, &right_signatures);

    // Rows whose content is unchanged but whose position changed are moves,
    // not a long run of changed cells. Match them before pairing the remaining
    // edited rows positionally.
    let mut rows_moved = Vec::new();
    for candidate in 0..left_signatures.len() {
        if left_match[candidate].is_some() || !left_has_content[candidate] {
            continue;
        }
        if let Some(target) = (0..right_signatures.len()).find(|target| {
            right_match[*target].is_none()
                && right_signatures[*target] == left_signatures[candidate]
        }) {
            left_match[candidate] = Some(target);
            right_match[target] = Some(candidate);
            if candidate != target {
                rows_moved.push(crate::model::SheetRowMove {
                    left_row: (candidate as u32)
                        .saturating_add(1)
                        .saturating_add(left.row_offset),
                    right_row: (target as u32)
                        .saturating_add(1)
                        .saturating_add(right.row_offset),
                });
            }
        }
    }
    let unmatched_left: Vec<usize> = (0..left_signatures.len())
        .filter(|index| left_match[*index].is_none())
        .collect();
    let unmatched_right: Vec<usize> = (0..right_signatures.len())
        .filter(|index| right_match[*index].is_none())
        .collect();
    for (left_row, right_row) in unmatched_left.iter().zip(unmatched_right.iter()) {
        left_match[*left_row] = Some(*right_row);
        right_match[*right_row] = Some(*left_row);
    }

    // Column alignment mirrors rows: keep columns in order where possible,
    // then pair moved columns by content, and finally pair edited columns
    // positionally. This avoids reporting every cell in a moved column.
    let (left_column_match, right_column_match, columns_moved) =
        align_sheet_columns_with(left, right, compare_formulas, &ignored_columns);

    let mut cells = Vec::new();
    let mut truncated = false;
    for (right_row, matched) in right_match.iter().enumerate() {
        match matched {
            Some(left_row) => {
                for right_column in 0..right.columns {
                    if ignored_columns.contains(&right_column) {
                        continue;
                    }
                    match right_column_match
                        .get(right_column as usize)
                        .copied()
                        .flatten()
                    {
                        Some(left_column) => {
                            if let Some(cell) = changed_sheet_cell_at(
                                left,
                                right,
                                *left_row as u32,
                                right_row as u32,
                                left_column as u32,
                                right_column,
                                compare_formulas,
                            ) {
                                push_sheet_cell(&mut cells, &mut truncated, max_cells, cell);
                            }
                        }
                        None => {
                            let right_value = right.value_ref(right_row as u32, right_column);
                            let right_formula = compare_formulas
                                .then(|| right.formula_ref(right_row as u32, right_column))
                                .flatten();
                            if right_value.is_none() && right_formula.is_none() {
                                continue;
                            }
                            push_sheet_cell(
                                &mut cells,
                                &mut truncated,
                                max_cells,
                                CellChange {
                                    column: cell_address(
                                        (right_row as u32).saturating_add(right.row_offset),
                                        right_column.saturating_add(right.column_offset),
                                    ),
                                    left: None,
                                    right: right_value.map(str::to_owned),
                                    left_formula: None,
                                    right_formula: right_formula.map(str::to_owned),
                                },
                            );
                        }
                    }
                }
            }
            None => {
                for column in 0..right.columns {
                    if ignored_columns.contains(&column) {
                        continue;
                    }
                    let right_value = right.value_ref(right_row as u32, column);
                    let right_formula = compare_formulas
                        .then(|| right.formula_ref(right_row as u32, column))
                        .flatten();
                    if right_value.is_none() && right_formula.is_none() {
                        continue;
                    }
                    push_sheet_cell(
                        &mut cells,
                        &mut truncated,
                        max_cells,
                        CellChange {
                            column: cell_address(
                                (right_row as u32).saturating_add(right.row_offset),
                                column.saturating_add(right.column_offset),
                            ),
                            left: None,
                            right: right_value.map(str::to_owned),
                            left_formula: None,
                            right_formula: right_formula.map(str::to_owned),
                        },
                    );
                }
            }
        }
    }
    for (left_row, matched) in left_match.iter().enumerate() {
        for left_column in 0..left.columns {
            if ignored_columns.contains(&left_column) {
                continue;
            }
            let removed = match matched {
                None => true,
                Some(_) => left_column_match
                    .get(left_column as usize)
                    .copied()
                    .flatten()
                    .is_none(),
            };
            if !removed {
                continue;
            }
            let left_value = left.value_ref(left_row as u32, left_column);
            let left_formula = compare_formulas
                .then(|| left.formula_ref(left_row as u32, left_column))
                .flatten();
            if left_value.is_none() && left_formula.is_none() {
                continue;
            }
            push_sheet_cell(
                &mut cells,
                &mut truncated,
                max_cells,
                CellChange {
                    column: cell_address(
                        (left_row as u32).saturating_add(left.row_offset),
                        left_column.saturating_add(left.column_offset),
                    ),
                    left: left_value.map(str::to_owned),
                    right: None,
                    left_formula: left_formula.map(str::to_owned),
                    right_formula: None,
                },
            );
        }
    }
    if cells.is_empty()
        && rows_moved.is_empty()
        && columns_moved.is_empty()
        && (left.row_offset != right.row_offset || left.column_offset != right.column_offset)
    {
        for row in 0..left.rows {
            for column in 0..left.columns {
                if ignored_columns.contains(&column) {
                    continue;
                }
                let value = left.value_ref(row, column);
                let formula = compare_formulas
                    .then(|| left.formula_ref(row, column))
                    .flatten();
                if value.is_none() && formula.is_none() {
                    continue;
                }
                push_sheet_cell(
                    &mut cells,
                    &mut truncated,
                    max_cells,
                    CellChange {
                        column: cell_address(
                            row.saturating_add(left.row_offset),
                            column.saturating_add(left.column_offset),
                        ),
                        left: value.map(str::to_owned),
                        right: None,
                        left_formula: formula.map(str::to_owned),
                        right_formula: None,
                    },
                );
            }
        }
        for row in 0..right.rows {
            for column in 0..right.columns {
                if ignored_columns.contains(&column) {
                    continue;
                }
                let value = right.value_ref(row, column);
                let formula = compare_formulas
                    .then(|| right.formula_ref(row, column))
                    .flatten();
                if value.is_none() && formula.is_none() {
                    continue;
                }
                push_sheet_cell(
                    &mut cells,
                    &mut truncated,
                    max_cells,
                    CellChange {
                        column: cell_address(
                            row.saturating_add(right.row_offset),
                            column.saturating_add(right.column_offset),
                        ),
                        left: None,
                        right: value.map(str::to_owned),
                        left_formula: None,
                        right_formula: formula.map(str::to_owned),
                    },
                );
            }
        }
    }
    (cells, rows_moved, columns_moved, truncated)
}

fn align_sheet_columns_with(
    left: &Sheet,
    right: &Sheet,
    compare_formulas: bool,
    ignored: &BTreeSet<u32>,
) -> (
    Vec<Option<usize>>,
    Vec<Option<usize>>,
    Vec<crate::model::SheetColumnMove>,
) {
    // Very wide sheets fall back to positional columns; the LCS table is
    // quadratic and would otherwise dominate memory.
    if left.columns.saturating_mul(right.columns) > 4_000_000 {
        return (
            (0..left.columns)
                .map(|column| (column < right.columns).then_some(column as usize))
                .collect(),
            (0..right.columns)
                .map(|column| (column < left.columns).then_some(column as usize))
                .collect(),
            Vec::new(),
        );
    }
    let mut left_signatures = Vec::with_capacity(left.columns as usize);
    let mut left_has_content = Vec::with_capacity(left.columns as usize);
    for column in 0..left.columns {
        let (signature, has_content) =
            sheet_column_signature(left, column, compare_formulas, ignored);
        left_signatures.push(signature);
        left_has_content.push(has_content);
    }
    let mut right_signatures = Vec::with_capacity(right.columns as usize);
    for column in 0..right.columns {
        let (signature, _) = sheet_column_signature(right, column, compare_formulas, ignored);
        right_signatures.push(signature);
    }
    let (mut left_match, mut right_match) = align_signatures(&left_signatures, &right_signatures);
    let mut moved = Vec::new();
    for candidate in 0..left_signatures.len() {
        if left_match[candidate].is_some() || !left_has_content[candidate] {
            continue;
        }
        if let Some(target) = (0..right_signatures.len()).find(|target| {
            right_match[*target].is_none()
                && right_signatures[*target] == left_signatures[candidate]
        }) {
            left_match[candidate] = Some(target);
            right_match[target] = Some(candidate);
            if candidate != target {
                moved.push(crate::model::SheetColumnMove {
                    left_column: column_name((candidate as u32).saturating_add(left.column_offset)),
                    right_column: column_name((target as u32).saturating_add(right.column_offset)),
                });
            }
        }
    }
    let unmatched_left: Vec<usize> = (0..left_signatures.len())
        .filter(|index| left_match[*index].is_none())
        .collect();
    let unmatched_right: Vec<usize> = (0..right_signatures.len())
        .filter(|index| right_match[*index].is_none())
        .collect();
    for (left_column, right_column) in unmatched_left.iter().zip(unmatched_right.iter()) {
        left_match[*left_column] = Some(*right_column);
        right_match[*right_column] = Some(*left_column);
    }
    (left_match, right_match, moved)
}

fn sheet_column_signature(
    sheet: &Sheet,
    column: u32,
    compare_formulas: bool,
    ignored: &BTreeSet<u32>,
) -> (SheetSignature, bool) {
    if ignored.contains(&column) {
        return (0, false);
    }
    let mut value: SheetSignature = 0;
    let mut has_content = false;
    for row in 0..sheet.rows {
        let index = sheet.cell_index(row, column);
        if let Some(index) = index {
            has_content |= sheet.cells.get(index).is_some();
            push_signature_cell_field(&mut value, sheet.cells.field_signature(index));
        } else {
            push_signature_cell_field(&mut value, None);
        }
        if compare_formulas {
            let raw_formula = sheet.formula_ref(row, column).unwrap_or("");
            let formula = if raw_formula.is_empty() {
                String::new()
            } else {
                normalize_formula(raw_formula)
            };
            has_content |= !formula.is_empty();
            push_signature_field(&mut value, &formula);
        }
    }
    (value, has_content)
}

fn compare_sheet_cells_positionally(
    left: &Sheet,
    right: &Sheet,
    compare_formulas: bool,
    max_cells: usize,
    ignored: &BTreeSet<u32>,
) -> (Vec<CellChange>, bool) {
    let mut cells = Vec::new();
    let mut truncated = false;
    let rows = left.rows.max(right.rows);
    let columns = left.columns.max(right.columns);
    for row in 0..rows {
        for column in 0..columns {
            if ignored.contains(&column) {
                continue;
            }
            match (row < left.rows, row < right.rows) {
                (true, true) => {
                    if let Some(cell) =
                        changed_sheet_cell(left, right, row, row, column, compare_formulas)
                    {
                        push_sheet_cell(&mut cells, &mut truncated, max_cells, cell);
                    }
                }
                (true, false) => {
                    let left_value = left.value_ref(row, column);
                    let left_formula = compare_formulas
                        .then(|| left.formula_ref(row, column))
                        .flatten();
                    if left_value.is_none() && left_formula.is_none() {
                        continue;
                    }
                    push_sheet_cell(
                        &mut cells,
                        &mut truncated,
                        max_cells,
                        CellChange {
                            column: cell_address(
                                row.saturating_add(left.row_offset),
                                column.saturating_add(left.column_offset),
                            ),
                            left: left_value.map(str::to_owned),
                            right: None,
                            left_formula: left_formula.map(str::to_owned),
                            right_formula: None,
                        },
                    );
                }
                (false, true) => {
                    let right_value = right.value_ref(row, column);
                    let right_formula = compare_formulas
                        .then(|| right.formula_ref(row, column))
                        .flatten();
                    if right_value.is_none() && right_formula.is_none() {
                        continue;
                    }
                    push_sheet_cell(
                        &mut cells,
                        &mut truncated,
                        max_cells,
                        CellChange {
                            column: cell_address(
                                row.saturating_add(right.row_offset),
                                column.saturating_add(right.column_offset),
                            ),
                            left: None,
                            right: right_value.map(str::to_owned),
                            left_formula: None,
                            right_formula: right_formula.map(str::to_owned),
                        },
                    );
                }
                (false, false) => continue,
            }
        }
    }
    (cells, truncated)
}

fn changed_sheet_cell(
    left: &Sheet,
    right: &Sheet,
    left_row: u32,
    right_row: u32,
    column: u32,
    compare_formulas: bool,
) -> Option<CellChange> {
    changed_sheet_cell_at(
        left,
        right,
        left_row,
        right_row,
        column,
        column,
        compare_formulas,
    )
}

#[allow(clippy::too_many_arguments)]
fn changed_sheet_cell_at(
    left: &Sheet,
    right: &Sheet,
    left_row: u32,
    right_row: u32,
    left_column: u32,
    right_column: u32,
    compare_formulas: bool,
) -> Option<CellChange> {
    let left_value = left.value_ref(left_row, left_column);
    let right_value = right.value_ref(right_row, right_column);
    let left_formula = compare_formulas
        .then(|| left.formula_ref(left_row, left_column))
        .flatten();
    let right_formula = compare_formulas
        .then(|| right.formula_ref(right_row, right_column))
        .flatten();
    if left_value == right_value && left_formula == right_formula {
        return None;
    }
    Some(CellChange {
        column: cell_address(
            right_row.saturating_add(right.row_offset),
            right_column.saturating_add(right.column_offset),
        ),
        left: left_value.map(str::to_owned),
        right: right_value.map(str::to_owned),
        left_formula: left_formula.map(str::to_owned),
        right_formula: right_formula.map(str::to_owned),
    })
}

fn push_sheet_cell(
    cells: &mut Vec<CellChange>,
    truncated: &mut bool,
    max_cells: usize,
    cell: CellChange,
) {
    if cell.left == cell.right && cell.left_formula == cell.right_formula {
        return;
    }
    if cells.len() < max_cells {
        cells.push(cell);
    } else {
        *truncated = true;
    }
}

#[cfg(test)]
fn sheet_row_signature(
    sheet: &Sheet,
    row: u32,
    compare_formulas: bool,
    ignored: &BTreeSet<String>,
) -> (SheetSignature, bool) {
    let ignored_columns = parse_ignored_columns(ignored);
    sheet_row_signature_with(sheet, row, compare_formulas, &ignored_columns)
}

fn sheet_row_signature_with(
    sheet: &Sheet,
    row: u32,
    compare_formulas: bool,
    ignored: &BTreeSet<u32>,
) -> (SheetSignature, bool) {
    let mut value: SheetSignature = 0;
    let mut has_content = false;
    for column in 0..sheet.columns {
        if ignored.contains(&column) {
            continue;
        }
        if let Some(index) = sheet.cell_index(row, column) {
            has_content |= sheet.cells.get(index).is_some();
            push_signature_cell_field(&mut value, sheet.cells.field_signature(index));
        } else {
            push_signature_cell_field(&mut value, None);
        }
        if compare_formulas {
            let raw_formula = sheet.formula_ref(row, column).unwrap_or("");
            let formula = if raw_formula.is_empty() {
                String::new()
            } else {
                normalize_formula(raw_formula)
            };
            has_content |= !formula.is_empty();
            push_signature_field(&mut value, &formula);
        }
    }
    (value, has_content)
}

fn normalize_formula(formula: &str) -> String {
    let mut normalized = String::new();
    let mut in_string = false;
    let mut characters = formula.chars().peekable();
    while let Some(character) = characters.next() {
        if in_string {
            normalized.push(character);
            if character == '"' {
                if characters.peek() == Some(&'"') {
                    if let Some(escaped) = characters.next() {
                        normalized.push(escaped);
                    }
                } else {
                    in_string = false;
                }
            }
        } else if character == '"' {
            in_string = true;
            normalized.push(character);
        } else if !character.is_whitespace() {
            normalized.extend(character.to_uppercase());
        }
    }
    normalized
}

#[derive(Debug, Clone, Default)]
struct SheetMeta {
    merges: BTreeSet<String>,
    used_range: Option<(u32, u32, u32, u32)>,
    hidden_rows: BTreeSet<u32>,
    hidden_columns: BTreeSet<u32>,
    drawings: BTreeSet<String>,
    charts: BTreeMap<String, String>,
    conditional_formats: BTreeSet<String>,
}

#[derive(Debug, Clone)]
struct XlsxSheetPart {
    name: String,
    part: String,
    hidden: bool,
}

#[derive(Debug, Default)]
struct XlsxMetadata {
    defined_names: BTreeMap<String, String>,
    sheets: BTreeMap<String, SheetMeta>,
    sheet_order: Vec<XlsxSheetPart>,
    /// True when the metadata scan saw every workbook sheet in order with a
    /// resolvable part and a recognized visibility state.
    fast_path_ok: bool,
}

struct SheetRef {
    name: String,
    relationship: String,
    hidden: bool,
    state_valid: bool,
}

struct ParsedDefinedName {
    name: String,
    local_sheet_id: Option<u32>,
    value: String,
}

fn record_sheet_ref(event: &quick_xml::events::BytesStart<'_>, sheet_refs: &mut Vec<SheetRef>) {
    let name = attribute_value(event, "name").unwrap_or_default();
    let relationship = attribute_value(event, "id").unwrap_or_default();
    if !name.is_empty() && !relationship.is_empty() {
        let state = attribute_value_strict(event, "state");
        let (hidden, state_valid) = match state.as_deref() {
            None | Some("visible") => (false, true),
            Some("hidden") | Some("veryHidden") => (true, true),
            Some(_) => (false, false),
        };
        sheet_refs.push(SheetRef {
            name,
            relationship,
            hidden,
            state_valid,
        });
    }
}

fn attribute_value_strict(event: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    for attribute in event.attributes().with_checks(false).flatten() {
        let attribute_key: &str = attribute.key.as_ref();
        if attribute_key == key {
            return attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|value| value.into_owned());
        }
    }
    None
}

fn xml_reference_text(reference: &quick_xml::events::BytesRef<'_>) -> String {
    if let Ok(Some(character)) = reference.resolve_char_ref() {
        return character.to_string();
    }
    let entity: &str = reference;
    if let Some(resolved) = quick_xml::escape::resolve_xml_entity(entity) {
        return resolved.to_string();
    }
    format!("&{entity};")
}

fn is_resource_limit_error(error: &str) -> bool {
    error.contains("budget exhausted")
        || error.contains("detailed-diff limit")
        || error.contains("archive entry exceeds")
        || error.contains("archive entry is too large")
        || error.contains("failed to reserve archive entry")
}

fn read_xlsx_metadata(package: &Package<'_>) -> std::result::Result<XlsxMetadata, String> {
    if !package.contains("xl/workbook.xml") {
        return Err("xlsx: missing xl/workbook.xml".to_string());
    }
    let workbook_xml = package.read_text("xl/workbook.xml")?;
    let mut metadata = XlsxMetadata::default();
    let mut sheet_refs: Vec<SheetRef> = Vec::new();
    let mut sheet_element_count = 0usize;
    let mut parsed_defined_names: Vec<ParsedDefinedName> = Vec::new();
    let mut reader = XmlReader::from_str(&workbook_xml);
    reader.config_mut().trim_text(false);
    let mut current_defined_name: Option<ParsedDefinedName> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => match event.local_name().as_ref() {
                "sheet" => {
                    sheet_element_count += 1;
                    record_sheet_ref(&event, &mut sheet_refs);
                }
                "definedName" => {
                    if let Some(name) = attribute_value(&event, "name") {
                        current_defined_name = Some(ParsedDefinedName {
                            name,
                            local_sheet_id: attribute_value(&event, "localSheetId")
                                .and_then(|value| value.trim().parse::<u32>().ok()),
                            value: String::new(),
                        });
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(event)) => match event.local_name().as_ref() {
                "sheet" => {
                    sheet_element_count += 1;
                    record_sheet_ref(&event, &mut sheet_refs);
                }
                "definedName" => {
                    if let Some(name) = attribute_value(&event, "name") {
                        parsed_defined_names.push(ParsedDefinedName {
                            name,
                            local_sheet_id: attribute_value(&event, "localSheetId")
                                .and_then(|value| value.trim().parse::<u32>().ok()),
                            value: String::new(),
                        });
                    }
                }
                _ => {}
            },
            Ok(Event::Text(event)) => {
                if let Some(current) = &mut current_defined_name {
                    current
                        .value
                        .push_str(&event.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Ok(Event::CData(event)) => {
                if let Some(current) = &mut current_defined_name {
                    current
                        .value
                        .push_str(&event.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if let Some(current) = &mut current_defined_name {
                    current.value.push_str(&xml_reference_text(&event));
                }
            }
            Ok(Event::End(event)) => {
                if event.local_name().as_ref() == "definedName"
                    && let Some(parsed) = current_defined_name.take()
                {
                    parsed_defined_names.push(parsed);
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }

    for parsed in parsed_defined_names {
        let key = match parsed.local_sheet_id {
            Some(index) => match sheet_refs.get(index as usize) {
                Some(sheet) => format!("{}!{}", sheet.name, parsed.name),
                None => format!("{}!{}", parsed.name, index),
            },
            None => parsed.name,
        };
        metadata.defined_names.insert(key, parsed.value);
    }

    let mut rels = BTreeMap::new();
    if package.contains("xl/_rels/workbook.xml.rels") {
        let rels_xml = package.read_text("xl/_rels/workbook.xml.rels")?;
        let mut reader = XmlReader::from_str(&rels_xml);
        reader.config_mut().trim_text(true);
        loop {
            match reader.read_event() {
                Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                    if event.local_name().as_ref() != "Relationship" {
                        continue;
                    }
                    let id = attribute_value(&event, "Id").unwrap_or_default();
                    let target = attribute_value(&event, "Target").unwrap_or_default();
                    let external = attribute_value(&event, "TargetMode")
                        .is_some_and(|mode| mode.eq_ignore_ascii_case("External"));
                    if !id.is_empty() && !target.is_empty() && !external {
                        rels.insert(id, resolve_part_path("xl", &target));
                    }
                }
                Ok(Event::Eof) => break,
                Ok(_) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    }

    let dxfs = read_dxfs(package)?;
    let raw_sheet_count = sheet_refs.len();
    let mut fast_sheet_state_valid = true;
    for sheet_ref in sheet_refs {
        let SheetRef {
            name: sheet_name,
            relationship,
            hidden,
            state_valid,
        } = sheet_ref;
        if !state_valid {
            fast_sheet_state_valid = false;
        }
        let Some(part) = rels.get(&relationship) else {
            continue;
        };
        let sheet_xml = match package.read_text(part) {
            Ok(xml) => xml,
            Err(error) if is_resource_limit_error(&error) => return Err(error),
            Err(_) => continue,
        };
        let mut sheet = SheetMeta::default();
        let mut min_row = u32::MAX;
        let mut max_row = 0u32;
        let mut min_column = u32::MAX;
        let mut max_column = 0u32;
        let mut row_index = 0u32;
        let mut col_index = 0u32;
        let mut in_sheet_data = false;
        let mut range_overflow = false;
        let mut drawing_ids = BTreeSet::new();
        let mut reader = XmlReader::from_str(&sheet_xml);
        reader.config_mut().trim_text(true);
        reader.config_mut().expand_empty_elements = true;
        loop {
            match reader.read_event() {
                Ok(Event::Start(event)) => match event.local_name().as_ref() {
                    "sheetData" => in_sheet_data = true,
                    "c" => {
                        let position = if in_sheet_data {
                            match attribute_text(&event, "r", parse_cell_reference) {
                                None => Some((row_index, col_index)),
                                Some(Some(position)) => {
                                    col_index = position.1;
                                    Some(position)
                                }
                                Some(None) => None,
                            }
                        } else {
                            attribute_text(&event, "r", parse_cell_reference).flatten()
                        };
                        if let Some((row, column)) = position {
                            min_row = min_row.min(row);
                            max_row = max_row.max(row);
                            min_column = min_column.min(column);
                            max_column = max_column.max(column);
                        }
                    }
                    "mergeCell" => {
                        if let Some(reference) = attribute_value(&event, "ref") {
                            sheet.merges.insert(reference);
                        }
                    }
                    "row" => {
                        let parsed_row = attribute_text(&event, "r", parse_row_number);
                        if xml_bool_attribute(&event, "hidden")
                            && let Some(Some(row)) = attribute_text(&event, "r", |value| {
                                parse_unsigned_decimal::<u32>(value.trim())
                            })
                            && row >= 1
                        {
                            sheet.hidden_rows.insert(row);
                        }
                        if in_sheet_data && let Some(Some(row)) = parsed_row {
                            row_index = row;
                        }
                    }
                    "col" => {
                        if xml_bool_attribute(&event, "hidden") {
                            let min = attribute_value(&event, "min")
                                .and_then(|value| value.trim().parse::<u32>().ok())
                                .unwrap_or(1)
                                .clamp(1, 16_384);
                            let max = attribute_value(&event, "max")
                                .and_then(|value| value.trim().parse::<u32>().ok())
                                .unwrap_or(min)
                                .clamp(min, 16_384);
                            for column in min..=max {
                                // OOXML column indexes are 1-based; internal
                                // paths use 0-based spreadsheet column names.
                                sheet.hidden_columns.insert(column - 1);
                            }
                        }
                    }
                    "drawing" => {
                        if let Some(id) = attribute_value(&event, "id") {
                            drawing_ids.insert(id);
                        }
                    }
                    _ => {}
                },
                Ok(Event::End(event)) => {
                    if in_sheet_data {
                        match event.local_name().as_ref() {
                            "c" => {
                                col_index = match col_index.checked_add(1) {
                                    Some(next) => next,
                                    None => {
                                        range_overflow = true;
                                        0
                                    }
                                };
                            }
                            "row" => {
                                row_index = match row_index.checked_add(1) {
                                    Some(next) => next,
                                    None => {
                                        range_overflow = true;
                                        0
                                    }
                                };
                                col_index = 0;
                            }
                            "sheetData" => in_sheet_data = false,
                            _ => {}
                        }
                    }
                }
                Ok(Event::Eof) => break,
                Ok(_) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        if range_overflow {
            min_row = 0;
            max_row = u32::MAX;
            min_column = 0;
            max_column = u32::MAX;
        }
        if !drawing_ids.is_empty() {
            let file = part.rsplit('/').next().unwrap_or(part.as_str());
            let directory = part
                .rsplit_once('/')
                .map(|(directory, _)| directory)
                .unwrap_or("xl/worksheets");
            let rels_name = format!("{directory}/_rels/{file}.rels");
            let sheet_rels = read_relationships(package, &rels_name, directory)?;
            for id in drawing_ids {
                if let Some(target) = sheet_rels.get(&id) {
                    sheet.drawings.insert(target.clone());
                } else {
                    sheet.drawings.insert(id);
                }
            }
        }
        sheet.charts = read_sheet_charts(package, &sheet.drawings)?;
        sheet.conditional_formats = read_conditional_formats(&sheet_xml, &dxfs);
        if min_row != u32::MAX {
            sheet.used_range = Some((min_row, max_row, min_column, max_column));
        }
        metadata.sheets.insert(sheet_name.clone(), sheet);
        metadata.sheet_order.push(XlsxSheetPart {
            name: sheet_name,
            part: part.clone(),
            hidden,
        });
    }
    metadata.fast_path_ok = raw_sheet_count > 0
        && sheet_element_count == raw_sheet_count
        && metadata.sheet_order.len() == raw_sheet_count
        && metadata.sheets.len() == raw_sheet_count
        && fast_sheet_state_valid;
    Ok(metadata)
}

fn xml_bool_attribute(event: &quick_xml::events::BytesStart<'_>, local: &str) -> bool {
    attribute_value(event, local).is_some_and(|value| {
        let value = value.trim();
        value == "1" || value.eq_ignore_ascii_case("true")
    })
}

fn read_dxfs(package: &Package<'_>) -> std::result::Result<Vec<String>, String> {
    let xml = match package.read_text("xl/styles.xml") {
        Ok(xml) => xml,
        Err(error) if is_resource_limit_error(&error) => return Err(error),
        Err(_) => return Ok(Vec::new()),
    };
    let mut dxfs = Vec::new();
    let mut in_dxfs = false;
    let mut current: Option<Vec<String>> = None;
    let mut reader = XmlReader::from_str(&xml);
    reader.config_mut().trim_text(true);
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => match event.local_name().as_ref() {
                "dxfs" => in_dxfs = true,
                "dxf" if in_dxfs => current = Some(Vec::new()),
                local if current.is_some() => {
                    if let Some(tokens) = &mut current {
                        tokens.push(dxf_token(local, &event));
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(event)) => match event.local_name().as_ref() {
                "dxf" if in_dxfs => dxfs.push(String::new()),
                local if current.is_some() => {
                    if let Some(tokens) = &mut current {
                        tokens.push(dxf_token(local, &event));
                    }
                }
                _ => {}
            },
            Ok(Event::End(event)) => match event.local_name().as_ref() {
                "dxf" if in_dxfs => {
                    if let Some(tokens) = current.take() {
                        dxfs.push(tokens.join("|"));
                    }
                }
                "dxfs" => in_dxfs = false,
                _ => {}
            },
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Ok(dxfs)
}

fn dxf_token(local: &str, event: &quick_xml::events::BytesStart<'_>) -> String {
    let mut attributes = Vec::new();
    for attribute in event.attributes().with_checks(false).flatten() {
        let key = attribute.key.as_ref();
        if key.starts_with("xmlns") {
            continue;
        }
        let value = attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .unwrap_or_default()
            .into_owned();
        attributes.push(format!("{key}={value}"));
    }
    attributes.sort();
    if attributes.is_empty() {
        local.to_string()
    } else {
        format!("{local}({})", attributes.join(","))
    }
}

fn read_conditional_formats(xml: &str, dxfs: &[String]) -> BTreeSet<String> {
    if !xml.contains("conditionalFormatting") {
        return BTreeSet::new();
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TextTarget {
        Formula,
        Sqref,
    }

    let mut formats = BTreeSet::new();
    let mut sqref = String::new();
    let mut rule: Option<String> = None;
    let mut formulas: Vec<String> = Vec::new();
    let mut elements: Vec<String> = Vec::new();
    let mut pending_rules: Vec<String> = Vec::new();
    let mut text_target: Option<TextTarget> = None;
    let mut text = String::new();
    let mut ext_depth = 0usize;
    let mut reader = XmlReader::from_str(xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                let local_name = event.local_name();
                match local_name.as_ref() {
                    "conditionalFormatting" => {
                        sqref = attribute_value(&event, "sqref").unwrap_or_default();
                    }
                    "cfRule" => {
                        rule = Some(conditional_rule_string(&event, dxfs));
                        formulas.clear();
                        elements.clear();
                        ext_depth = 0;
                    }
                    "formula" if rule.is_some() => {
                        text_target = Some(TextTarget::Formula);
                        text.clear();
                    }
                    "f" if rule.is_some() && text_target.is_none() => {
                        text_target = Some(TextTarget::Formula);
                        text.clear();
                    }
                    "sqref" if rule.is_none() => {
                        text_target = Some(TextTarget::Sqref);
                        text.clear();
                        sqref.clear();
                    }
                    "extLst" if rule.is_some() => {
                        ext_depth = 1;
                    }
                    local if rule.is_some() => {
                        if ext_depth > 0 {
                            ext_depth += 1;
                        } else if text_target.is_none() {
                            elements.push(dxf_token(local, &event));
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                let local_name = event.local_name();
                match local_name.as_ref() {
                    "cfRule" => {
                        pending_rules.push(conditional_rule_string(&event, dxfs));
                    }
                    "formula" | "f" | "extLst" if rule.is_some() => {}
                    "sqref" if rule.is_none() => {}
                    local if rule.is_some() && ext_depth == 0 && text_target.is_none() => {
                        elements.push(dxf_token(local, &event));
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(event)) => {
                if text_target.is_some() {
                    text.push_str(&event.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Ok(Event::CData(event)) => {
                if text_target.is_some() {
                    text.push_str(&event.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if text_target.is_some() {
                    text.push_str(&xml_reference_text(&event));
                }
            }
            Ok(Event::End(event)) => {
                let local_name = event.local_name();
                match local_name.as_ref() {
                    "formula" | "f" if text_target == Some(TextTarget::Formula) => {
                        let formula = text.trim();
                        if !formula.is_empty() {
                            formulas.push(formula.to_string());
                        }
                        text.clear();
                        text_target = None;
                    }
                    "sqref" if text_target == Some(TextTarget::Sqref) => {
                        sqref = text.trim().to_string();
                        text.clear();
                        text_target = None;
                    }
                    "cfRule" => {
                        text_target = None;
                        text.clear();
                        ext_depth = 0;
                        if let Some(rule) = rule.take() {
                            let mut entry = rule;
                            if !elements.is_empty() {
                                entry.push_str("|elements=");
                                entry.push_str(&elements.join("|"));
                            }
                            if !formulas.is_empty() {
                                entry.push_str("|formula=");
                                entry.push_str(&formulas.join(";"));
                            }
                            pending_rules.push(entry);
                        }
                    }
                    "conditionalFormatting" => {
                        for entry in pending_rules.drain(..) {
                            formats.insert(format!("{sqref}|{entry}"));
                        }
                        sqref.clear();
                        text_target = None;
                        text.clear();
                    }
                    _ if ext_depth > 0 => {
                        ext_depth -= 1;
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    for entry in pending_rules {
        formats.insert(format!("{sqref}|{entry}"));
    }
    formats
}

fn conditional_rule_string(event: &quick_xml::events::BytesStart<'_>, dxfs: &[String]) -> String {
    let mut parts = Vec::new();
    for key in [
        "type",
        "operator",
        "priority",
        "dxfId",
        "text",
        "timePeriod",
        "rank",
        "stdDev",
        "stopIfTrue",
        "aboveAverage",
        "bottom",
        "percent",
        "equalAverage",
    ] {
        if let Some(value) = attribute_value(event, key) {
            parts.push(format!("{key}={value}"));
            if key == "dxfId"
                && let Ok(index) = value.parse::<usize>()
                && let Some(dxf) = dxfs.get(index)
            {
                parts.push(format!("dxf={dxf}"));
            }
        }
    }
    parts.join(",")
}

fn read_sheet_charts(
    package: &Package<'_>,
    drawings: &BTreeSet<String>,
) -> std::result::Result<BTreeMap<String, String>, String> {
    let mut charts = BTreeMap::new();
    for drawing_part in drawings {
        let drawing_xml = match package.read_text(drawing_part) {
            Ok(xml) => xml,
            Err(error) if is_resource_limit_error(&error) => return Err(error),
            Err(_) => continue,
        };
        let base = drawing_part
            .rsplit_once('/')
            .map(|(directory, _)| directory)
            .unwrap_or("xl/drawings");
        let drawing_file = drawing_part
            .rsplit('/')
            .next()
            .unwrap_or(drawing_part.as_str());
        let drawing_rels_name = format!("{base}/_rels/{drawing_file}.rels");
        let chart_rels = read_relationships(package, &drawing_rels_name, base)?;
        let mut reader = XmlReader::from_str(&drawing_xml);
        reader.config_mut().trim_text(true);
        loop {
            match reader.read_event() {
                Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                    if event.local_name().as_ref() != "chart" {
                        continue;
                    }
                    let Some(id) = attribute_value(&event, "id") else {
                        continue;
                    };
                    let Some(chart_part) = chart_rels.get(&id) else {
                        continue;
                    };
                    match package.read_text(chart_part) {
                        Ok(chart_xml) => {
                            charts.insert(chart_part.clone(), hex_digest(chart_xml.as_bytes()));
                        }
                        Err(error) if is_resource_limit_error(&error) => return Err(error),
                        Err(_) => {}
                    }
                }
                Ok(Event::Eof) => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    Ok(charts)
}

fn read_relationships(
    package: &Package<'_>,
    rels_name: &str,
    base: &str,
) -> std::result::Result<BTreeMap<String, String>, String> {
    let xml = match package.read_text(rels_name) {
        Ok(xml) => xml,
        Err(error) if is_resource_limit_error(&error) => return Err(error),
        Err(_) => return Ok(BTreeMap::new()),
    };
    let mut rels = BTreeMap::new();
    let mut reader = XmlReader::from_str(&xml);
    reader.config_mut().trim_text(true);
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                if event.local_name().as_ref() != "Relationship" {
                    continue;
                }
                let id = attribute_value(&event, "Id").unwrap_or_default();
                let target = attribute_value(&event, "Target").unwrap_or_default();
                let external = attribute_value(&event, "TargetMode")
                    .is_some_and(|mode| mode.eq_ignore_ascii_case("External"));
                if !id.is_empty() && !target.is_empty() && !external {
                    rels.insert(id, resolve_part_path(base, &target));
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(_) => return Ok(rels),
        }
    }
    Ok(rels)
}
fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn attribute_text<R>(
    event: &quick_xml::events::BytesStart<'_>,
    local: &str,
    transform: impl FnOnce(&str) -> R,
) -> Option<R> {
    for attribute in event.attributes().with_checks(false).flatten() {
        let key = attribute.key.as_ref();
        let matches_local = key == local
            || (key.len() > local.len()
                && key.ends_with(local)
                && key.as_bytes()[key.len() - local.len() - 1] == b':');
        if matches_local {
            let value = attribute.normalized_value(XmlVersion::Implicit1_0).ok()?;
            return Some(transform(&value));
        }
    }
    None
}

fn attribute_value(event: &quick_xml::events::BytesStart<'_>, local: &str) -> Option<String> {
    attribute_text(event, local, str::to_owned)
}

fn resolve_part_path(base: &str, target: &str) -> String {
    let absolute = target.starts_with('/');
    let mut parts: Vec<&str> = if absolute {
        Vec::new()
    } else {
        base.split('/').filter(|part| !part.is_empty()).collect()
    };
    for part in target.trim_start_matches('/').split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn set_difference(left: &BTreeSet<String>, right: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
    let added = right.difference(left).cloned().collect();
    let removed = left.difference(right).cloned().collect();
    (added, removed)
}

fn compare_defined_names(
    left: Option<&XlsxMetadata>,
    right: Option<&XlsxMetadata>,
) -> Vec<FieldChange> {
    let empty = BTreeMap::new();
    let left = left.map(|meta| &meta.defined_names).unwrap_or(&empty);
    let right = right.map(|meta| &meta.defined_names).unwrap_or(&empty);
    let names: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
    names
        .into_iter()
        .filter(|name| left.get(*name) != right.get(*name))
        .map(|name| FieldChange {
            path: format!("defined_name/{name}"),
            left: left.get(name).cloned(),
            right: right.get(name).cloned(),
        })
        .collect()
}

fn compare_chart_hashes(
    sheet: &str,
    left: &BTreeMap<String, String>,
    right: &BTreeMap<String, String>,
) -> Vec<FieldChange> {
    let names: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
    names
        .into_iter()
        .filter(|name| left.get(*name) != right.get(*name))
        .map(|name| FieldChange {
            path: format!("{sheet}/chart[{name}]"),
            left: left
                .get(name)
                .map(|hash| hash[..hash.len().min(12)].to_string()),
            right: right
                .get(name)
                .map(|hash| hash[..hash.len().min(12)].to_string()),
        })
        .collect()
}

fn compare_hidden_dimensions(sheet: &str, left: &SheetMeta, right: &SheetMeta) -> Vec<FieldChange> {
    let mut changes = Vec::new();
    let rows: BTreeSet<&u32> = left
        .hidden_rows
        .iter()
        .chain(right.hidden_rows.iter())
        .collect();
    for row in rows {
        let left_hidden = left.hidden_rows.contains(row);
        let right_hidden = right.hidden_rows.contains(row);
        if left_hidden != right_hidden {
            changes.push(FieldChange {
                path: format!("{sheet}/row[{row}]/hidden"),
                left: Some(left_hidden.to_string()),
                right: Some(right_hidden.to_string()),
            });
        }
    }
    let columns: BTreeSet<&u32> = left
        .hidden_columns
        .iter()
        .chain(right.hidden_columns.iter())
        .collect();
    for column in columns {
        let left_hidden = left.hidden_columns.contains(column);
        let right_hidden = right.hidden_columns.contains(column);
        if left_hidden != right_hidden {
            changes.push(FieldChange {
                path: format!("{sheet}/column[{}]/hidden", column_name(*column)),
                left: Some(left_hidden.to_string()),
                right: Some(right_hidden.to_string()),
            });
        }
    }
    changes
}

#[derive(Clone, Copy)]
enum CellSpan {
    Local(usize, usize),
    Shared(usize),
}

#[derive(Default)]
struct CellGrid {
    spans: Vec<Option<CellSpan>>,
    text: String,
    shared: Option<Arc<FastStringTable>>,
}

impl CellGrid {
    fn with_capacity(cells: usize) -> Self {
        Self {
            spans: Vec::with_capacity(cells),
            text: String::new(),
            shared: None,
        }
    }

    fn push_str(&mut self, value: &str) {
        if value.is_empty() {
            self.spans.push(None);
            return;
        }
        let start = self.text.len();
        self.text.push_str(value);
        self.spans
            .push(Some(CellSpan::Local(start, self.text.len())));
    }

    fn push_formatted(&mut self, write: impl FnOnce(&mut String)) {
        let start = self.text.len();
        write(&mut self.text);
        if self.text.len() == start {
            self.spans.push(None);
        } else {
            self.spans
                .push(Some(CellSpan::Local(start, self.text.len())));
        }
    }

    fn push_data(&mut self, data: Option<&Data>) {
        use std::fmt::Write as _;
        match data {
            None | Some(Data::Empty) => self.spans.push(None),
            Some(Data::String(value)) => self.push_str(value),
            Some(Data::Float(value)) => {
                if value.fract() == 0.0 {
                    self.push_formatted(|out| {
                        let _ = write!(out, "{value:.0}");
                    });
                } else {
                    self.push_formatted(|out| {
                        let _ = write!(out, "{value}");
                    });
                }
            }
            Some(Data::Int(value)) => self.push_formatted(|out| {
                let _ = write!(out, "{value}");
            }),
            Some(Data::Bool(value)) => self.push_formatted(|out| {
                let _ = write!(out, "{value}");
            }),
            Some(Data::DateTime(value)) => self.push_formatted(|out| {
                let _ = write!(out, "{value:?}");
            }),
            Some(Data::DateTimeIso(value)) | Some(Data::DurationIso(value)) => {
                self.push_str(value);
            }
            Some(Data::Error(value)) => self.push_formatted(|out| {
                let _ = write!(out, "#{value:?}");
            }),
        }
    }

    fn push_data_ref(&mut self, data: Option<&DataRef<'_>>, max_text_bytes: usize) -> bool {
        use std::fmt::Write as _;
        let start = self.text.len();
        match data {
            None | Some(DataRef::Empty) => {
                self.spans.push(None);
                return true;
            }
            Some(DataRef::String(value)) => {
                if start.saturating_add(value.len()) > max_text_bytes {
                    return false;
                }
                self.push_str(value);
                return true;
            }
            Some(DataRef::SharedString(value)) => {
                if start.saturating_add(value.len()) > max_text_bytes {
                    return false;
                }
                self.push_str(value);
                return true;
            }
            Some(DataRef::DateTimeIso(value)) | Some(DataRef::DurationIso(value)) => {
                if start.saturating_add(value.len()) > max_text_bytes {
                    return false;
                }
                self.push_str(value);
                return true;
            }
            Some(DataRef::Float(value)) => {
                if value.fract() == 0.0 {
                    let _ = write!(&mut self.text, "{value:.0}");
                } else {
                    let _ = write!(&mut self.text, "{value}");
                }
            }
            Some(DataRef::Int(value)) => {
                let _ = write!(&mut self.text, "{value}");
            }
            Some(DataRef::Bool(value)) => {
                let _ = write!(&mut self.text, "{value}");
            }
            Some(DataRef::DateTime(value)) => {
                let _ = write!(&mut self.text, "{value:?}");
            }
            Some(DataRef::Error(value)) => {
                let _ = write!(&mut self.text, "#{value:?}");
            }
        }
        if self.text.len() > max_text_bytes {
            return false;
        }
        let end = self.text.len();
        if end == start {
            self.spans.push(None);
        } else {
            self.spans.push(Some(CellSpan::Local(start, end)));
        }
        true
    }

    fn field_signature(&self, index: usize) -> Option<(usize, SheetSignature)> {
        match self.spans.get(index)?.as_ref()? {
            CellSpan::Local(start, end) => {
                let value = self.text.get(*start..*end)?;
                (!value.is_empty()).then(|| (value.len(), hash_signature_bytes(value.as_bytes())))
            }
            CellSpan::Shared(shared_index) => self.shared.as_ref()?.field_signature(*shared_index),
        }
    }

    fn get(&self, index: usize) -> Option<&str> {
        match self.spans.get(index)?.as_ref()? {
            CellSpan::Local(start, end) => self.text.get(*start..*end),
            CellSpan::Shared(shared_index) => self
                .shared
                .as_ref()?
                .get(*shared_index)
                .filter(|value| !value.is_empty()),
        }
    }
}

struct Sheet {
    rows: u32,
    columns: u32,
    row_offset: u32,
    column_offset: u32,
    cells: CellGrid,
    /// Flat row-major formula grid; empty when formulas were not loaded.
    formulas: Vec<Option<String>>,
    hidden: bool,
}

impl Sheet {
    #[cfg(test)]
    fn from_cells(
        rows: u32,
        columns: u32,
        cells: Vec<Vec<Option<String>>>,
        formulas: Vec<Vec<Option<String>>>,
        hidden: bool,
    ) -> Self {
        let mut grid = CellGrid::with_capacity((rows as usize).saturating_mul(columns as usize));
        for row in 0..rows as usize {
            for column in 0..columns as usize {
                let value = cells
                    .get(row)
                    .and_then(|values| values.get(column))
                    .and_then(|value| value.as_deref());
                grid.push_str(value.unwrap_or(""));
            }
        }
        let mut flat_formulas =
            Vec::with_capacity((rows as usize).saturating_mul(columns as usize));
        for row in 0..rows as usize {
            for column in 0..columns as usize {
                flat_formulas.push(
                    formulas
                        .get(row)
                        .and_then(|values| values.get(column))
                        .cloned()
                        .flatten(),
                );
            }
        }
        Self {
            rows,
            columns,
            row_offset: 0,
            column_offset: 0,
            cells: grid,
            formulas: flat_formulas,
            hidden,
        }
    }

    fn cell_index(&self, row: u32, column: u32) -> Option<usize> {
        if row >= self.rows || column >= self.columns {
            return None;
        }
        (row as usize)
            .checked_mul(self.columns as usize)?
            .checked_add(column as usize)
    }

    fn value_ref(&self, row: u32, column: u32) -> Option<&str> {
        self.cells.get(self.cell_index(row, column)?)
    }

    fn formula_ref(&self, row: u32, column: u32) -> Option<&str> {
        self.formulas
            .get(self.cell_index(row, column)?)
            .and_then(|value| value.as_deref())
    }

    fn fingerprint(&self) -> SheetSignature {
        let offsets = (u64::from(self.row_offset) << 32) | u64::from(self.column_offset);
        let mut value = combine_signature_field(0, 8, u128::from(offsets));
        for row in 0..self.rows {
            for column in 0..self.columns {
                let digest = self
                    .cell_index(row, column)
                    .and_then(|index| self.cells.field_signature(index));
                push_signature_cell_field(&mut value, digest);
                push_signature_field(&mut value, self.formula_ref(row, column).unwrap_or(""));
            }
        }
        value
    }
}

struct Workbook {
    /// Workbook order is meaningful: Excel and LibreOffice let users reorder
    /// sheets, and that order is visible in the tab bar. Keep the parser's
    /// order instead of sorting names alphabetically.
    sheets: Vec<(String, Sheet)>,
}

impl Workbook {
    fn names(&self) -> Vec<String> {
        self.sheets.iter().map(|(name, _)| name.clone()).collect()
    }

    fn sheet(&self, name: &str) -> Option<&Sheet> {
        self.sheets
            .iter()
            .find_map(|(sheet_name, sheet)| (sheet_name == name).then_some(sheet))
    }
}

#[derive(Default)]
struct FastStringTable {
    text: String,
    spans: Vec<Option<(usize, usize)>>,
    digests: Vec<SheetSignature>,
}

impl FastStringTable {
    fn get(&self, index: usize) -> Option<&str> {
        let span = self.spans.get(index)?;
        Some(match span {
            Some((start, end)) => self.text.get(*start..*end).unwrap_or(""),
            None => "",
        })
    }

    fn field_signature(&self, index: usize) -> Option<(usize, SheetSignature)> {
        let span = self.spans.get(index)?.as_ref()?;
        Some((span.1 - span.0, *self.digests.get(index)?))
    }
}

struct FastCell {
    row: u32,
    col: u32,
    span: Option<CellSpan>,
}

fn parse_row_number(value: &str) -> Option<u32> {
    let bytes = value.as_bytes();
    let digits_start = bytes.iter().position(|byte| byte.is_ascii_digit())?;
    if !bytes[..digits_start]
        .iter()
        .all(|byte| byte.is_ascii_alphabetic())
    {
        return None;
    }
    let row = parse_unsigned_decimal::<u32>(&value[digits_start..])?;
    row.checked_sub(1)
}

fn parse_unsigned_decimal<T: std::str::FromStr>(value: &str) -> Option<T> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<T>().ok()
}

fn read_fast_v_element(reader: &mut XmlReader<&[u8]>, output: &mut String) -> Option<()> {
    loop {
        match reader.read_event() {
            Ok(Event::Text(event)) => {
                output.push_str(&event.xml_content(XmlVersion::Implicit1_0));
            }
            Ok(Event::End(event)) if event.local_name().as_ref() == "v" => return Some(()),
            Ok(Event::Eof) | Err(_) => return None,
            Ok(_) => return None,
        }
    }
}

fn append_fast_xml_reference(
    reference: &quick_xml::events::BytesRef<'_>,
    output: &mut String,
) -> Option<()> {
    let decoded: &str = reference;
    if let Some(resolved) = quick_xml::escape::resolve_xml_entity(decoded) {
        output.push_str(resolved);
        return Some(());
    }
    match reference.resolve_char_ref() {
        Ok(Some(character)) => {
            output.push(character);
            Some(())
        }
        _ => None,
    }
}

fn has_excel_xml_escape(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0usize;
    while let Some(relative) = value[index..].find("_x") {
        let start = index + relative;
        if start + 7 <= bytes.len()
            && bytes[start + 2..start + 6]
                .iter()
                .all(|byte| byte.is_ascii_hexdigit())
            && bytes[start + 6] == b'_'
        {
            return true;
        }
        index = start + 1;
    }
    false
}

/// Parses an inline string, shared-string item, or other OOXML rich-text
/// element until `closing`, matching calamine's per-`<t>` whitespace handling.
fn read_fast_xml_string(
    reader: &mut XmlReader<&[u8]>,
    closing: &str,
    output: &mut String,
    t_scratch: &mut String,
) -> Option<()> {
    let mut in_phonetic = false;
    let mut in_t = false;
    let mut preserve_space = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => match event.local_name().as_ref() {
                "rPh" => in_phonetic = true,
                "t" if !in_phonetic => {
                    if in_t {
                        return None;
                    }
                    in_t = true;
                    preserve_space = attribute_text(&event, "space", |value| value == "preserve")
                        .unwrap_or(false);
                    t_scratch.clear();
                }
                _ => {}
            },
            Ok(Event::Empty(_)) => {}
            Ok(Event::End(event)) => {
                let local = event.local_name();
                let name = local.as_ref();
                if name == closing {
                    if in_t || in_phonetic {
                        return None;
                    }
                    return Some(());
                }
                match name {
                    "t" if in_t => {
                        in_t = false;
                        let value = if preserve_space {
                            t_scratch.as_str()
                        } else {
                            t_scratch.trim_matches([' ', '\t', '\r', '\n'])
                        };
                        if has_excel_xml_escape(value) {
                            return None;
                        }
                        output.push_str(value);
                    }
                    "rPh" => in_phonetic = false,
                    _ => {}
                }
            }
            Ok(Event::Text(event)) => {
                if in_t {
                    t_scratch.push_str(&event.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Ok(Event::CData(event)) => {
                if in_t {
                    t_scratch.push_str(&event.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if in_t {
                    append_fast_xml_reference(&event, t_scratch)?;
                }
            }
            Ok(Event::Eof) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

fn parse_shared_strings_xml(xml: &str, max_text_bytes: usize) -> Option<FastStringTable> {
    let mut reader = XmlReader::from_str(xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().expand_empty_elements = true;
    let mut table = FastStringTable::default();
    let mut scratch = String::new();
    let mut t_scratch = String::new();
    let mut seen_root = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                let local = event.local_name();
                let name = local.as_ref();
                if !seen_root {
                    if name != "sst" {
                        return None;
                    }
                    seen_root = true;
                } else if name == "si" {
                    scratch.clear();
                    read_fast_xml_string(&mut reader, "si", &mut scratch, &mut t_scratch)?;
                    let start = table.text.len();
                    if scratch.is_empty() {
                        table.spans.push(None);
                        table.digests.push(0);
                    } else {
                        if start.saturating_add(scratch.len()) > max_text_bytes {
                            return None;
                        }
                        let digest = hash_signature_bytes(scratch.as_bytes());
                        table.text.push_str(&scratch);
                        table.spans.push(Some((start, table.text.len())));
                        table.digests.push(digest);
                    }
                }
            }
            Ok(Event::Empty(event)) => {
                let local = event.local_name();
                let name = local.as_ref();
                if !seen_root {
                    if name != "sst" {
                        return None;
                    }
                    seen_root = true;
                } else if name == "si" {
                    return None;
                }
            }
            Ok(Event::Eof) => {
                if !seen_root {
                    return None;
                }
                break;
            }
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    Some(table)
}

type FastSheetResult = Option<Result<(u32, u32, u32, u32, CellGrid), ()>>;

fn parse_xlsx_sheet_xml(
    xml: &str,
    shared: &Arc<FastStringTable>,
    safety_limit: u64,
    max_text_bytes: usize,
) -> FastSheetResult {
    #[derive(Clone, Copy)]
    enum CellType {
        Numeric,
        Shared,
        InlineStr,
        Bool,
        Unsupported,
    }
    enum CellValue {
        Empty,
        Number(f64),
        Bool(bool),
        Shared(usize),
        String,
    }

    let mut reader = XmlReader::from_str(xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().expand_empty_elements = true;
    let mut root_seen = false;
    let mut sheet_data_seen = false;
    let mut row_index = 0u32;
    let mut col_index = 0u32;
    let mut arena = String::new();
    let mut cells: Vec<FastCell> = Vec::new();
    let mut value_scratch = String::new();
    let mut v_scratch = String::new();
    let mut t_scratch = String::new();
    let mut min_row = u32::MAX;
    let mut max_row = 0u32;
    let mut min_col = u32::MAX;
    let mut max_col = 0u32;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                let local = event.local_name();
                let name = local.as_ref();
                if !root_seen {
                    if name != "worksheet" {
                        return None;
                    }
                    root_seen = true;
                    continue;
                }
                if !sheet_data_seen {
                    if name == "sheetData" {
                        sheet_data_seen = true;
                    }
                    continue;
                }
                match name {
                    "row" => match attribute_text(&event, "r", parse_row_number) {
                        None => {}
                        Some(Some(row)) => row_index = row,
                        Some(None) => return None,
                    },
                    "c" => {
                        if attribute_text(&event, "s", |_| ()).is_some() {
                            return None;
                        }
                        let cell_type = match attribute_text(&event, "t", |value| match value {
                            "n" => CellType::Numeric,
                            "s" => CellType::Shared,
                            "inlineStr" => CellType::InlineStr,
                            "b" => CellType::Bool,
                            _ => CellType::Unsupported,
                        }) {
                            None => CellType::Numeric,
                            Some(CellType::Unsupported) => return None,
                            Some(cell_type) => cell_type,
                        };
                        let position = match attribute_text(&event, "r", parse_cell_reference) {
                            None => (row_index, col_index),
                            Some(Some(position)) => {
                                col_index = position.1;
                                position
                            }
                            Some(None) => return None,
                        };
                        let mut pending = CellValue::Empty;
                        loop {
                            match reader.read_event() {
                                Ok(Event::Start(child)) => match child.local_name().as_ref() {
                                    "f" => return None,
                                    "v" => {
                                        v_scratch.clear();
                                        read_fast_v_element(&mut reader, &mut v_scratch)?;
                                        pending = match cell_type {
                                            CellType::Numeric => {
                                                if v_scratch.is_empty() {
                                                    CellValue::Empty
                                                } else {
                                                    let value = v_scratch.parse::<f64>().ok()?;
                                                    CellValue::Number(value)
                                                }
                                            }
                                            CellType::Shared => {
                                                if v_scratch.is_empty() {
                                                    CellValue::Empty
                                                } else {
                                                    let index = parse_unsigned_decimal(&v_scratch)?;
                                                    CellValue::Shared(index)
                                                }
                                            }
                                            CellType::Bool => {
                                                let trimmed = v_scratch.trim();
                                                if trimmed.is_empty() {
                                                    CellValue::Empty
                                                } else if trimmed == "0"
                                                    || trimmed.eq_ignore_ascii_case("false")
                                                {
                                                    CellValue::Bool(false)
                                                } else if trimmed == "1"
                                                    || trimmed.eq_ignore_ascii_case("true")
                                                {
                                                    CellValue::Bool(true)
                                                } else {
                                                    return None;
                                                }
                                            }
                                            CellType::InlineStr => CellValue::Empty,
                                            CellType::Unsupported => return None,
                                        };
                                    }
                                    "is" => {
                                        value_scratch.clear();
                                        read_fast_xml_string(
                                            &mut reader,
                                            "is",
                                            &mut value_scratch,
                                            &mut t_scratch,
                                        )?;
                                        pending = CellValue::String;
                                    }
                                    _ => return None,
                                },
                                Ok(Event::Empty(child)) => {
                                    if child.local_name().as_ref() == "f" {
                                        return None;
                                    }
                                }
                                Ok(Event::End(end)) => {
                                    if end.local_name().as_ref() == "c" {
                                        break;
                                    }
                                }
                                Ok(Event::Eof) | Err(_) => return None,
                                Ok(_) => {}
                            }
                        }
                        let (present, span) = match pending {
                            CellValue::Empty => (false, None),
                            CellValue::Number(value) => {
                                let start = arena.len();
                                use std::fmt::Write as _;
                                if value.fract() == 0.0 {
                                    let _ = write!(&mut arena, "{value:.0}");
                                } else {
                                    let _ = write!(&mut arena, "{value}");
                                }
                                if arena.len() > max_text_bytes {
                                    return Some(Err(()));
                                }
                                (
                                    true,
                                    (arena.len() > start)
                                        .then_some(CellSpan::Local(start, arena.len())),
                                )
                            }
                            CellValue::Bool(value) => {
                                let start = arena.len();
                                use std::fmt::Write as _;
                                let _ = write!(&mut arena, "{value}");
                                if arena.len() > max_text_bytes {
                                    return Some(Err(()));
                                }
                                (
                                    true,
                                    (arena.len() > start)
                                        .then_some(CellSpan::Local(start, arena.len())),
                                )
                            }
                            CellValue::Shared(index) => {
                                shared.get(index)?;
                                (true, Some(CellSpan::Shared(index)))
                            }
                            CellValue::String => {
                                let start = arena.len();
                                if start.saturating_add(value_scratch.len()) > max_text_bytes {
                                    return Some(Err(()));
                                }
                                arena.push_str(&value_scratch);
                                (
                                    true,
                                    (arena.len() > start)
                                        .then_some(CellSpan::Local(start, arena.len())),
                                )
                            }
                        };
                        if present {
                            if cells.len() as u64 >= safety_limit {
                                return Some(Err(()));
                            }
                            cells.push(FastCell {
                                row: position.0,
                                col: position.1,
                                span,
                            });
                            min_row = min_row.min(position.0);
                            max_row = max_row.max(position.0);
                            min_col = min_col.min(position.1);
                            max_col = max_col.max(position.1);
                            let dense_len = (u64::from(max_row - min_row) + 1)
                                .saturating_mul(u64::from(max_col - min_col) + 1);
                            if dense_len > safety_limit {
                                return Some(Err(()));
                            }
                        }
                        col_index = match col_index.checked_add(1) {
                            Some(next) => next,
                            None => return Some(Err(())),
                        };
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                let local = event.local_name();
                let name = local.as_ref();
                if !root_seen && name != "worksheet" {
                    return None;
                }
            }
            Ok(Event::End(event)) => {
                if sheet_data_seen {
                    match event.local_name().as_ref() {
                        "row" => {
                            row_index = match row_index.checked_add(1) {
                                Some(next) => next,
                                None => return Some(Err(())),
                            };
                            col_index = 0;
                        }
                        "sheetData" => break,
                        _ => {}
                    }
                }
            }
            Ok(Event::Eof) => return None,
            Err(_) => return None,
            Ok(_) => {}
        }
    }
    if !root_seen || !sheet_data_seen {
        return None;
    }
    if cells.is_empty() {
        return Some(Ok((0, 0, 0, 0, CellGrid::default())));
    }
    let rows = max_row.checked_sub(min_row)?.checked_add(1)?;
    let columns = max_col.checked_sub(min_col)?.checked_add(1)?;
    let dense_len = u64::from(rows).checked_mul(u64::from(columns))?;
    if dense_len > safety_limit {
        return Some(Err(()));
    }
    let dense_len = usize::try_from(dense_len).ok()?;
    let mut spans = vec![None; dense_len];
    let column_count = columns as usize;
    for cell in cells {
        let row = (cell.row - min_row) as usize;
        let col = (cell.col - min_col) as usize;
        let index = row.checked_mul(column_count)?.checked_add(col)?;
        if let Some(slot) = spans.get_mut(index) {
            *slot = cell.span;
        }
    }
    Some(Ok((
        rows,
        columns,
        min_row,
        min_col,
        CellGrid {
            spans,
            text: arena,
            shared: Some(Arc::clone(shared)),
        },
    )))
}

fn read_xlsx_workbook_fast(
    package: &Package<'_>,
    metadata: &XlsxMetadata,
    max_cells: usize,
    max_entry_bytes: u64,
) -> std::result::Result<Option<(Workbook, bool)>, String> {
    if !metadata.fast_path_ok {
        return Ok(None);
    }
    let max_text_bytes = workbook_text_limit(max_entry_bytes);
    let shared = Arc::new(if package.contains("xl/sharedStrings.xml") {
        let xml = match package.read_text_unbudgeted("xl/sharedStrings.xml") {
            Ok(xml) => xml,
            Err(error) if is_resource_limit_error(&error) => return Err(error),
            Err(_) => return Ok(None),
        };
        match parse_shared_strings_xml(&xml, max_text_bytes) {
            Some(table) => table,
            None => return Ok(None),
        }
    } else {
        FastStringTable::default()
    });
    let safety_limit =
        u64::try_from(max_cells.saturating_mul(64).max(1_000_000)).unwrap_or(u64::MAX);
    let mut sheets = Vec::with_capacity(metadata.sheet_order.len());
    let mut input_truncated = false;
    for part in &metadata.sheet_order {
        let oversized_range = metadata
            .sheets
            .get(&part.name)
            .and_then(|sheet| sheet.used_range)
            .map(|(min_row, max_row, min_column, max_column)| {
                let rows = u64::from(max_row - min_row) + 1;
                let columns = u64::from(max_column - min_column) + 1;
                rows.saturating_mul(columns) > safety_limit
            })
            .unwrap_or(false);
        if oversized_range {
            input_truncated = true;
            sheets.push((
                part.name.clone(),
                Sheet {
                    rows: 0,
                    columns: 0,
                    row_offset: 0,
                    column_offset: 0,
                    cells: CellGrid::default(),
                    formulas: Vec::new(),
                    hidden: part.hidden,
                },
            ));
            continue;
        }
        let xml = match package.read_text_unbudgeted(&part.part) {
            Ok(xml) => xml,
            Err(error) if is_resource_limit_error(&error) => return Err(error),
            Err(_) => return Ok(None),
        };
        let parsed = match parse_xlsx_sheet_xml(&xml, &shared, safety_limit, max_text_bytes) {
            Some(parsed) => parsed,
            None => return Ok(None),
        };
        match parsed {
            Ok((rows, columns, row_offset, column_offset, cells)) => {
                sheets.push((
                    part.name.clone(),
                    Sheet {
                        rows,
                        columns,
                        row_offset,
                        column_offset,
                        cells,
                        formulas: Vec::new(),
                        hidden: part.hidden,
                    },
                ));
            }
            Err(()) => {
                input_truncated = true;
                sheets.push((
                    part.name.clone(),
                    Sheet {
                        rows: 0,
                        columns: 0,
                        row_offset: 0,
                        column_offset: 0,
                        cells: CellGrid::default(),
                        formulas: Vec::new(),
                        hidden: part.hidden,
                    },
                ));
            }
        }
    }
    Ok(Some((Workbook { sheets }, input_truncated)))
}

fn workbook_text_limit(max_entry_bytes: u64) -> usize {
    usize::try_from(max_entry_bytes.min(64 * 1024 * 1024)).unwrap_or(usize::MAX)
}

fn read_workbook(
    bytes: &[u8],
    max_cells: usize,
    metadata: Option<&XlsxMetadata>,
    load_formulas: bool,
    max_entry_bytes: u64,
) -> std::result::Result<(Workbook, bool), String> {
    let cursor = std::io::Cursor::new(bytes);
    let mut workbook = open_workbook_auto_from_rs(cursor).map_err(|error| error.to_string())?;
    let names = workbook.sheet_names().to_owned();
    let visibility: BTreeMap<String, bool> = workbook
        .sheets_metadata()
        .iter()
        .map(|sheet| {
            (
                sheet.name.clone(),
                !matches!(sheet.visible, SheetVisible::Visible),
            )
        })
        .collect();
    let safety_limit =
        u64::try_from(max_cells.saturating_mul(64).max(1_000_000)).unwrap_or(u64::MAX);
    let max_text_bytes = workbook_text_limit(max_entry_bytes);
    let mut sheets = Vec::with_capacity(names.len());
    let mut input_truncated = false;

    for name in names {
        // Calamine stores a dense rectangle. A sparse sheet with cells at A1
        // and XFD1048576 would otherwise allocate the full 17-billion-cell
        // bounding box before any comparison limit applies. Preflight the raw
        // sheet XML and skip the sheet when the real used range is too large.
        let oversized_range = metadata
            .and_then(|metadata| metadata.sheets.get(&name))
            .and_then(|sheet| sheet.used_range)
            .map(|(min_row, max_row, min_column, max_column)| {
                let rows = u64::from(max_row - min_row) + 1;
                let columns = u64::from(max_column - min_column) + 1;
                rows.saturating_mul(columns) > safety_limit
            })
            .unwrap_or(false);
        if oversized_range {
            input_truncated = true;
            sheets.push((
                name.clone(),
                Sheet {
                    rows: 0,
                    columns: 0,
                    row_offset: 0,
                    column_offset: 0,
                    cells: CellGrid::default(),
                    formulas: Vec::new(),
                    hidden: visibility.get(&name).copied().unwrap_or(false),
                },
            ));
            continue;
        }
        let formula_range = load_formulas
            .then(|| workbook.worksheet_formula(&name).ok())
            .flatten();
        if metadata.is_some() {
            let range = match workbook.worksheet_range_ref(&name) {
                Ok(range) => range,
                Err(error) => return Err(format!("sheet {name}: {error}")),
            };
            let (rows, columns) = range.get_size();
            let (row_start, column_start) = range.start().unwrap_or((0, 0));
            let cell_count = rows.saturating_mul(columns);
            let mut cells = CellGrid::with_capacity(cell_count);
            let mut formulas = if load_formulas {
                Vec::with_capacity(cell_count)
            } else {
                Vec::new()
            };
            let mut raw_rows = range.rows();
            let mut text_overflow = false;
            'read_rows: for row in 0..rows {
                let raw_row = raw_rows.next().unwrap_or(&[]);
                for column in 0..columns {
                    if !cells.push_data_ref(raw_row.get(column), max_text_bytes) {
                        text_overflow = true;
                        break 'read_rows;
                    }
                    if load_formulas {
                        let formula = match (
                            row_start.checked_add(row as u32),
                            column_start.checked_add(column as u32),
                        ) {
                            (Some(row), Some(column)) => formula_range
                                .as_ref()
                                .and_then(|range| range.get_value((row, column)))
                                .cloned()
                                .filter(|value| !value.is_empty()),
                            _ => None,
                        };
                        formulas.push(formula);
                    }
                }
            }
            if text_overflow {
                input_truncated = true;
                sheets.push((
                    name.clone(),
                    Sheet {
                        rows: 0,
                        columns: 0,
                        row_offset: 0,
                        column_offset: 0,
                        cells: CellGrid::default(),
                        formulas: Vec::new(),
                        hidden: visibility.get(&name).copied().unwrap_or(false),
                    },
                ));
                continue;
            }
            sheets.push((
                name.clone(),
                Sheet {
                    rows: rows as u32,
                    columns: columns as u32,
                    row_offset: row_start,
                    column_offset: column_start,
                    cells,
                    formulas,
                    hidden: visibility.get(&name).copied().unwrap_or(false),
                },
            ));
            continue;
        }
        let range = match workbook.worksheet_range(&name) {
            Ok(range) => range,
            Err(error) => return Err(format!("sheet {name}: {error}")),
        };
        let (rows, columns) = range.get_size();
        let (row_start, column_start) = range.start().unwrap_or((0, 0));
        let cell_count = rows.saturating_mul(columns);
        let mut cells = CellGrid::with_capacity(cell_count);
        let mut formulas = if load_formulas {
            Vec::with_capacity(cell_count)
        } else {
            Vec::new()
        };
        let mut raw_rows = range.rows();
        for row in 0..rows {
            let raw_row = raw_rows.next().unwrap_or(&[]);
            for column in 0..columns {
                cells.push_data(raw_row.get(column));
                if load_formulas {
                    let formula = match (
                        row_start.checked_add(row as u32),
                        column_start.checked_add(column as u32),
                    ) {
                        (Some(row), Some(column)) => formula_range
                            .as_ref()
                            .and_then(|range| range.get_value((row, column)))
                            .cloned()
                            .filter(|value| !value.is_empty()),
                        _ => None,
                    };
                    formulas.push(formula);
                }
            }
        }
        sheets.push((
            name.clone(),
            Sheet {
                rows: rows as u32,
                columns: columns as u32,
                row_offset: row_start,
                column_offset: column_start,
                cells,
                formulas,
                hidden: visibility.get(&name).copied().unwrap_or(false),
            },
        ));
    }

    Ok((Workbook { sheets }, input_truncated))
}

fn parse_cell_reference(reference: &str) -> Option<(u32, u32)> {
    let mut column = 0u32;
    let mut index = 0usize;
    for byte in reference.bytes() {
        if !byte.is_ascii_alphabetic() {
            break;
        }
        column = column
            .checked_mul(26)?
            .checked_add(u32::from(byte.to_ascii_uppercase() - b'A') + 1)?;
        index += 1;
    }
    if index == 0 {
        return None;
    }
    let row = parse_unsigned_decimal::<u32>(&reference[index..])?;
    if row == 0 || column == 0 {
        return None;
    }
    Some((row - 1, column - 1))
}

fn cell_address(row: u32, column: u32) -> String {
    let mut output = String::with_capacity(8);
    push_column_name(&mut output, column);
    use std::fmt::Write as _;
    let _ = write!(output, "{}", u64::from(row) + 1);
    output
}

fn push_column_name(output: &mut String, mut column: u32) {
    let mut letters = [0u8; 8];
    let mut start = letters.len();
    loop {
        start -= 1;
        letters[start] = b'A' + (column % 26) as u8;
        if column < 26 {
            break;
        }
        column = column / 26 - 1;
    }
    if let Ok(text) = std::str::from_utf8(&letters[start..]) {
        output.push_str(text);
    }
}

fn column_name(column: u32) -> String {
    let mut output = String::with_capacity(3);
    push_column_name(&mut output, column);
    output
}

#[cfg(test)]
#[path = "../../tests/unit/diff/workbook.rs"]
mod tests;

pub fn compare_workbooks(
    left: &[u8],
    right: &[u8],
    format: &str,
    max_cells: usize,
    compare_formulas: bool,
    ignore_columns: &[String],
) -> std::result::Result<WorkbookDiff, String> {
    compare_workbooks_with_budget(
        left,
        right,
        format,
        max_cells,
        compare_formulas,
        ignore_columns,
        Arc::new(ResourceBudget::default()),
        u64::MAX / 2,
    )
}
