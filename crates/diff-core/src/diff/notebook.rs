use crate::model::{NotebookCellDiff, NotebookDiff};
use serde_json::{Map, Value, json};
use similar::{Algorithm, DiffOp, capture_diff_slices};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
struct Cell {
    id: Option<String>,
    cell_type: String,
    source: String,
    outputs: Value,
    execution_count: Value,
    value: Value,
}

#[derive(Debug, Clone)]
struct Notebook {
    value: Value,
    cells: Vec<Cell>,
}

#[derive(Debug, Clone)]
pub struct NotebookMergeResult {
    pub text: String,
    pub clean: bool,
}

pub fn compare_notebooks(
    left: &[u8],
    right: &[u8],
    max_changes: usize,
) -> std::result::Result<NotebookDiff, String> {
    let left = parse_notebook(left)?;
    let right = parse_notebook(right)?;
    if has_unique_cell_ids(&left) && has_unique_cell_ids(&right) {
        return Ok(compare_notebooks_by_id(&left, &right, max_changes));
    }
    let left_signatures: Vec<String> = left.cells.iter().map(signature).collect();
    let right_signatures: Vec<String> = right.cells.iter().map(signature).collect();
    let ops = capture_diff_slices(Algorithm::Myers, &left_signatures, &right_signatures);

    let mut cells_added = 0;
    let mut cells_removed = 0;
    let mut changed_cells = Vec::new();
    let mut truncated = false;

    for op in ops {
        match op {
            DiffOp::Equal { .. } => {}
            DiffOp::Insert { new_len, .. } => cells_added += new_len,
            DiffOp::Delete { old_len, .. } => cells_removed += old_len,
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                let paired = old_len.min(new_len);
                for offset in 0..paired {
                    if changed_cells.len() >= max_changes {
                        truncated = true;
                        break;
                    }
                    let old_cell = &left.cells[old_index + offset];
                    let new_cell = &right.cells[new_index + offset];
                    if let Some(change) = compare_cell(old_cell, new_cell, new_index + offset + 1) {
                        changed_cells.push(change);
                    }
                }
                cells_removed += old_len.saturating_sub(paired);
                cells_added += new_len.saturating_sub(paired);
            }
        }
    }

    Ok(NotebookDiff {
        left_cells: left.cells.len(),
        right_cells: right.cells.len(),
        cells_added,
        cells_removed,
        cells_moved: moved_cells(&left, &right),
        changed_cells,
        truncated,
    })
}

fn compare_notebooks_by_id(left: &Notebook, right: &Notebook, max_changes: usize) -> NotebookDiff {
    let right_index: BTreeMap<&str, (usize, &Cell)> = right
        .cells
        .iter()
        .enumerate()
        .filter_map(|(index, cell)| cell.id.as_deref().map(|id| (id, (index, cell))))
        .collect();
    let left_ids: BTreeSet<&str> = left
        .cells
        .iter()
        .filter_map(|cell| cell.id.as_deref())
        .collect();

    let mut cells_removed = 0;
    let mut changed_cells = Vec::new();
    let mut truncated = false;
    for old_cell in &left.cells {
        let Some(id) = old_cell.id.as_deref() else {
            continue;
        };
        let Some((index, new_cell)) = right_index.get(id) else {
            cells_removed += 1;
            continue;
        };
        if let Some(change) = compare_cell(old_cell, new_cell, index + 1) {
            if changed_cells.len() < max_changes {
                changed_cells.push(change);
            } else {
                truncated = true;
            }
        }
    }

    let cells_added = right
        .cells
        .iter()
        .filter(|cell| cell.id.as_deref().is_some_and(|id| !left_ids.contains(id)))
        .count();

    NotebookDiff {
        left_cells: left.cells.len(),
        right_cells: right.cells.len(),
        cells_added,
        cells_removed,
        cells_moved: moved_cells(left, right),
        changed_cells,
        truncated,
    }
}

fn has_unique_cell_ids(notebook: &Notebook) -> bool {
    let mut ids = BTreeSet::new();
    notebook
        .cells
        .iter()
        .all(|cell| cell.id.as_deref().is_some_and(|id| ids.insert(id)))
}

fn moved_cells(left: &Notebook, right: &Notebook) -> usize {
    if !has_unique_cell_ids(left) || !has_unique_cell_ids(right) {
        let left_signatures: Vec<String> = left.cells.iter().map(signature).collect();
        let right_signatures: Vec<String> = right.cells.iter().map(signature).collect();
        let left_refs: Vec<&str> = left_signatures.iter().map(String::as_str).collect();
        let right_refs: Vec<&str> = right_signatures.iter().map(String::as_str).collect();
        let common = multiset_common_count(&left_signatures, &right_signatures);
        return common.saturating_sub(lcs_len(&left_refs, &right_refs));
    }
    let left_ids: Vec<&str> = left
        .cells
        .iter()
        .filter_map(|cell| cell.id.as_deref())
        .collect();
    let right_ids: Vec<&str> = right
        .cells
        .iter()
        .filter_map(|cell| cell.id.as_deref())
        .collect();
    if left_ids.is_empty() || right_ids.is_empty() {
        return 0;
    }
    let common = left_ids.iter().filter(|id| right_ids.contains(id)).count();
    common.saturating_sub(lcs_len(&left_ids, &right_ids))
}

fn multiset_common_count(left: &[String], right: &[String]) -> usize {
    let mut left_sorted: Vec<&str> = left.iter().map(String::as_str).collect();
    let mut right_sorted: Vec<&str> = right.iter().map(String::as_str).collect();
    left_sorted.sort_unstable();
    right_sorted.sort_unstable();
    let mut left_index = 0;
    let mut right_index = 0;
    let mut common = 0;
    while left_index < left_sorted.len() && right_index < right_sorted.len() {
        match left_sorted[left_index].cmp(right_sorted[right_index]) {
            std::cmp::Ordering::Less => left_index += 1,
            std::cmp::Ordering::Greater => right_index += 1,
            std::cmp::Ordering::Equal => {
                common += 1;
                left_index += 1;
                right_index += 1;
            }
        }
    }
    common
}

fn lcs_len(left: &[&str], right: &[&str]) -> usize {
    let mut previous = vec![0usize; right.len() + 1];
    let mut current = vec![0usize; right.len() + 1];
    for left_id in left {
        for (index, right_id) in right.iter().enumerate() {
            current[index + 1] = if left_id == right_id {
                previous[index] + 1
            } else {
                previous[index + 1].max(current[index])
            };
        }
        std::mem::swap(&mut previous, &mut current);
        current.fill(0);
    }
    previous[right.len()]
}

fn compare_cell(old: &Cell, new: &Cell, index: usize) -> Option<NotebookCellDiff> {
    let source_changed = old.source != new.source;
    let outputs_changed = old.outputs != new.outputs;
    let execution_changed = old.execution_count != new.execution_count;
    // `NotebookCellDiff` has dedicated flags for source, outputs, execution
    // count and cell type only. Keep metadata, attachments and any other cell
    // fields from silently producing an equal result: they mark the cell as
    // changed even when none of the dedicated detail flags apply.
    let other_fields_changed = cell_other_fields_changed(old, new);
    if !source_changed
        && !outputs_changed
        && !execution_changed
        && !other_fields_changed
        && old.cell_type == new.cell_type
    {
        return None;
    }

    let source = source_changed.then(|| {
        let mut diff = crate::diff::text::compare_text(&old.source, &new.source, 3, 100);
        diff.format = "cell".to_string();
        diff.encoding_left = "notebook".to_string();
        diff.encoding_right = "notebook".to_string();
        diff
    });

    Some(NotebookCellDiff {
        index,
        cell_type: new.cell_type.clone(),
        source,
        outputs_changed,
        execution_changed,
    })
}

pub fn merge_notebooks(
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
) -> std::result::Result<NotebookMergeResult, String> {
    let base = parse_notebook(base)?;
    let ours = parse_notebook(ours)?;
    let theirs = parse_notebook(theirs)?;

    let all_have_unique_ids =
        has_unique_cell_ids(&base) && has_unique_cell_ids(&ours) && has_unique_cell_ids(&theirs);

    let (merged_cells, mut clean) = if all_have_unique_ids {
        merge_by_id(&base, &ours, &theirs)?
    } else {
        merge_by_index(&base, &ours, &theirs)?
    };

    let base_root = base
        .value
        .as_object()
        .ok_or_else(|| "notebook root is not an object".to_string())?;
    let ours_root = ours
        .value
        .as_object()
        .ok_or_else(|| "notebook root is not an object".to_string())?;
    let theirs_root = theirs
        .value
        .as_object()
        .ok_or_else(|| "notebook root is not an object".to_string())?;

    let mut root = Map::new();
    let mut root_keys = BTreeSet::new();
    for object in [base_root, ours_root, theirs_root] {
        root_keys.extend(object.keys().filter(|key| key.as_str() != "cells").cloned());
    }
    for key in root_keys {
        let (value, key_clean) = merge_json(
            base_root.get(&key),
            ours_root.get(&key),
            theirs_root.get(&key),
        );
        if let Some(value) = value {
            root.insert(key, value);
        }
        clean &= key_clean;
    }
    root.insert("cells".to_string(), Value::Array(merged_cells));

    let text = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|error| format!("cannot serialize notebook: {error}"))?;
    Ok(NotebookMergeResult { text, clean })
}

fn merge_by_id(
    base: &Notebook,
    ours: &Notebook,
    theirs: &Notebook,
) -> std::result::Result<(Vec<Value>, bool), String> {
    let base_map = id_map(base);
    let ours_map = id_map(ours);
    let theirs_map = id_map(theirs);
    let mut clean = true;
    let mut merged: BTreeMap<String, Value> = BTreeMap::new();

    for base_cell in &base.cells {
        let Some(id) = &base_cell.id else {
            continue;
        };
        let ours_cell = ours_map.get(id);
        let theirs_cell = theirs_map.get(id);
        match (ours_cell, theirs_cell) {
            (None, None) => {}
            (None, Some(theirs_cell)) => {
                // We deleted the cell. If theirs is unchanged, honor the
                // deletion; a delete-versus-edit is a conflict, so keep the
                // edited cell and mark the merge dirty.
                if !cell_equal(base_cell, theirs_cell) {
                    merged.insert(id.clone(), theirs_cell.value.clone());
                    clean = false;
                }
            }
            (Some(ours_cell), None) => {
                if !cell_equal(base_cell, ours_cell) {
                    merged.insert(id.clone(), ours_cell.value.clone());
                    clean = false;
                }
            }
            (Some(ours_cell), Some(theirs_cell)) => {
                let (cell, cell_clean) = merge_cell(base_cell, ours_cell, theirs_cell)?;
                merged.insert(id.clone(), cell);
                clean &= cell_clean;
            }
        }
    }

    for (id, ours_cell) in &ours_map {
        if base_map.contains_key(id) {
            continue;
        }
        if let Some(theirs_cell) = theirs_map.get(id)
            && !cell_equal(ours_cell, theirs_cell)
        {
            merged.insert(id.clone(), merge_added_cell(ours_cell, theirs_cell));
            clean = false;
            continue;
        }
        merged.insert(id.clone(), ours_cell.value.clone());
    }
    for (id, theirs_cell) in &theirs_map {
        if base_map.contains_key(id) || ours_map.contains_key(id) {
            continue;
        }
        merged.insert(id.clone(), theirs_cell.value.clone());
    }

    let base_common: Vec<String> = base
        .cells
        .iter()
        .filter_map(|cell| cell.id.clone())
        .filter(|id| {
            ours_map.contains_key(id) && theirs_map.contains_key(id) && merged.contains_key(id)
        })
        .collect();
    let ours_common: Vec<String> = ours
        .cells
        .iter()
        .filter_map(|cell| cell.id.clone())
        .filter(|id| base_map.contains_key(id) && merged.contains_key(id))
        .collect();
    let theirs_common: Vec<String> = theirs
        .cells
        .iter()
        .filter_map(|cell| cell.id.clone())
        .filter(|id| base_map.contains_key(id) && merged.contains_key(id))
        .collect();
    let ours_reordered = ours_common != base_common;
    let theirs_reordered = theirs_common != base_common;
    if ours_reordered && theirs_reordered && ours_common != theirs_common {
        clean = false;
    }

    let merged_ids: BTreeSet<String> = merged.keys().cloned().collect();
    let base_order = cell_order(base, &merged_ids);
    let ours_order = cell_order(ours, &merged_ids);
    let theirs_order = cell_order(theirs, &merged_ids);
    let mut order = if ours_reordered {
        ours_order.clone()
    } else if theirs_reordered {
        theirs_order.clone()
    } else {
        base_order
    };
    insert_missing_cells(&mut order, &ours_order);
    insert_missing_cells(&mut order, &theirs_order);
    for id in &merged_ids {
        if !order.contains(id) {
            order.push(id.clone());
        }
    }

    let cells = order
        .into_iter()
        .filter_map(|id| merged.remove(&id))
        .collect();
    Ok((cells, clean))
}

fn cell_order(notebook: &Notebook, merged_ids: &BTreeSet<String>) -> Vec<String> {
    notebook
        .cells
        .iter()
        .filter_map(|cell| cell.id.clone())
        .filter(|id| merged_ids.contains(id))
        .collect()
}

/// Insert cells missing from the primary order next to the anchors they
/// follow/precede in `side_order`, so additions keep their notebook position
/// instead of always being appended to the end.
fn insert_missing_cells(order: &mut Vec<String>, side_order: &[String]) {
    let mut pending: Vec<String> = Vec::new();
    for id in side_order {
        if order.contains(id) {
            if !pending.is_empty() {
                let anchor = order
                    .iter()
                    .position(|existing| existing == id)
                    .unwrap_or(order.len());
                for (offset, pending_id) in pending.drain(..).enumerate() {
                    order.insert(anchor + offset, pending_id);
                }
            }
        } else if !pending.contains(id) {
            pending.push(id.clone());
        }
    }
    order.extend(pending);
}

fn merge_added_cell(ours: &Cell, theirs: &Cell) -> Value {
    match merge_cell_with_base(None, ours, theirs) {
        Ok((cell, _)) => cell,
        Err(_) => ours.value.clone(),
    }
}

fn merge_by_index(
    base: &Notebook,
    ours: &Notebook,
    theirs: &Notebook,
) -> std::result::Result<(Vec<Value>, bool), String> {
    let count = base
        .cells
        .len()
        .max(ours.cells.len())
        .max(theirs.cells.len());
    let mut clean = true;
    let mut cells = Vec::new();
    for index in 0..count {
        match (
            base.cells.get(index),
            ours.cells.get(index),
            theirs.cells.get(index),
        ) {
            (Some(base_cell), Some(ours_cell), Some(theirs_cell)) => {
                let (cell, cell_clean) = merge_cell(base_cell, ours_cell, theirs_cell)?;
                cells.push(cell);
                clean &= cell_clean;
            }
            (None, Some(ours_cell), Some(theirs_cell)) => {
                if cell_equal(ours_cell, theirs_cell) {
                    cells.push(ours_cell.value.clone());
                } else {
                    clean = false;
                    cells.push(merge_added_cell(ours_cell, theirs_cell));
                }
            }
            (Some(base_cell), Some(ours_cell), None) => {
                // Theirs deleted the cell. Honor the deletion unless ours
                // changed it, in which case keep the edit and mark a conflict.
                if !cell_equal(base_cell, ours_cell) {
                    clean = false;
                    cells.push(ours_cell.value.clone());
                }
            }
            (Some(base_cell), None, Some(theirs_cell)) => {
                if !cell_equal(base_cell, theirs_cell) {
                    clean = false;
                    cells.push(theirs_cell.value.clone());
                }
            }
            (_, Some(ours_cell), None) => cells.push(ours_cell.value.clone()),
            (_, None, Some(theirs_cell)) => cells.push(theirs_cell.value.clone()),
            (_, None, None) => {}
        }
    }
    Ok((cells, clean))
}

fn merge_cell(
    base: &Cell,
    ours: &Cell,
    theirs: &Cell,
) -> std::result::Result<(Value, bool), String> {
    merge_cell_with_base(Some(base), ours, theirs)
}

fn merge_cell_with_base(
    base: Option<&Cell>,
    ours: &Cell,
    theirs: &Cell,
) -> std::result::Result<(Value, bool), String> {
    let base_object = match base {
        Some(cell) => Some(
            cell.value
                .as_object()
                .ok_or_else(|| "notebook cell is not an object".to_string())?,
        ),
        None => None,
    };
    let ours_object = ours
        .value
        .as_object()
        .ok_or_else(|| "notebook cell is not an object".to_string())?;
    let theirs_object = theirs
        .value
        .as_object()
        .ok_or_else(|| "notebook cell is not an object".to_string())?;

    let mut clean = true;
    let mut keys = BTreeSet::new();
    for object in [base_object, Some(ours_object), Some(theirs_object)]
        .into_iter()
        .flatten()
    {
        keys.extend(
            object
                .keys()
                .filter(|key| key.as_str() != "source")
                .cloned(),
        );
    }

    let mut merged = Map::new();
    for key in keys {
        let (value, key_clean) = merge_json(
            base_object.and_then(|object| object.get(&key)),
            ours_object.get(&key),
            theirs_object.get(&key),
        );
        if let Some(value) = value {
            merged.insert(key, value);
        }
        clean &= key_clean;
    }

    let has_source = base_object.is_some_and(|object| object.contains_key("source"))
        || ours_object.contains_key("source")
        || theirs_object.contains_key("source");
    if has_source {
        let base_source = base.map(|cell| cell.source.as_str()).unwrap_or("");
        let source = match diffy::merge(base_source, &ours.source, &theirs.source) {
            Ok(text) => text,
            Err(text) => {
                clean = false;
                text
            }
        };
        let template = if ours_object.contains_key("source") {
            &ours.value
        } else if theirs_object.contains_key("source") {
            &theirs.value
        } else {
            base.map(|cell| &cell.value).unwrap_or(&ours.value)
        };
        merged.insert("source".to_string(), source_value(template, &source));
    }

    Ok((Value::Object(merged), clean))
}

/// Three-way merge for arbitrary JSON metadata/field values. Objects merge
/// recursively key by key; scalars and arrays use the standard
/// ours-if-unchanged-else-theirs-if-unchanged-else-conflict rule, keeping ours
/// on conflict and reporting the merge as dirty.
fn merge_json(
    base: Option<&Value>,
    ours: Option<&Value>,
    theirs: Option<&Value>,
) -> (Option<Value>, bool) {
    if ours == base {
        return (theirs.cloned(), true);
    }
    if theirs == base || ours == theirs {
        return (ours.cloned(), true);
    }
    let base_object = match base {
        Some(Value::Object(object)) => Some(object),
        None => None,
        _ => return (ours.cloned(), false),
    };
    if let (Some(Value::Object(ours_object)), Some(Value::Object(theirs_object))) = (ours, theirs) {
        let empty = Map::new();
        let base_object = base_object.unwrap_or(&empty);
        let mut merged = Map::new();
        let mut clean = true;
        let mut keys = BTreeSet::new();
        for object in [base_object, ours_object, theirs_object] {
            keys.extend(object.keys().cloned());
        }
        for key in keys {
            let (value, key_clean) = merge_json(
                base_object.get(&key),
                ours_object.get(&key),
                theirs_object.get(&key),
            );
            if let Some(value) = value {
                merged.insert(key, value);
            }
            clean &= key_clean;
        }
        return (Some(Value::Object(merged)), clean);
    }
    (ours.cloned(), false)
}

fn source_value(original: &Value, source: &str) -> Value {
    if original
        .get("source")
        .map(Value::is_string)
        .unwrap_or(false)
    {
        Value::String(source.to_string())
    } else {
        Value::Array(
            source
                .split_inclusive('\n')
                .map(|line| Value::String(line.to_string()))
                .collect(),
        )
    }
}

fn parse_notebook(bytes: &[u8]) -> std::result::Result<Notebook, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    let cells = value
        .get("cells")
        .and_then(Value::as_array)
        .ok_or_else(|| "notebook has no cells array".to_string())?;
    let mut parsed = Vec::with_capacity(cells.len());
    for cell in cells {
        parsed.push(parse_cell(cell)?);
    }
    Ok(Notebook {
        value,
        cells: parsed,
    })
}

fn parse_cell(value: &Value) -> std::result::Result<Cell, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "notebook cell is not an object".to_string())?;
    let cell_type = object
        .get("cell_type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let source_value = object.get("source").cloned().unwrap_or(Value::Null);
    let source = if let Some(text) = source_value.as_str() {
        text.to_string()
    } else {
        source_value
            .as_array()
            .map(|lines| lines.iter().filter_map(Value::as_str).collect::<String>())
            .unwrap_or_default()
    };
    Ok(Cell {
        id: object.get("id").and_then(Value::as_str).map(str::to_string),
        cell_type,
        source,
        outputs: object.get("outputs").cloned().unwrap_or(Value::Null),
        execution_count: object
            .get("execution_count")
            .cloned()
            .unwrap_or(Value::Null),
        value: value.clone(),
    })
}

fn signature(cell: &Cell) -> String {
    // Execution counts are part of a cell's identity when IDs are missing;
    // otherwise a rerun-only change matches the signature and is skipped
    // before `compare_cell` can report it. Serialize the whole cell (including
    // metadata, attachments and unknown fields) with source normalized to its
    // joined text so string/array encodings of the same source stay equal.
    let mut object = cell.value.as_object().cloned().unwrap_or_default();
    object.insert("source".to_string(), Value::String(cell.source.clone()));
    serde_json::to_string(&Value::Object(object)).unwrap_or_default()
}

fn cell_equal(left: &Cell, right: &Cell) -> bool {
    left.cell_type == right.cell_type
        && left.source == right.source
        && left.outputs == right.outputs
        && left.execution_count == right.execution_count
        && !cell_other_fields_changed(left, right)
}

/// Compare cell fields other than the standard ones represented directly on
/// `Cell`/`NotebookCellDiff`: id, metadata (tags, collapsed, execution info),
/// attachments and any custom fields. Source is handled separately because
/// notebooks may encode the same text as a string or an array of lines.
fn cell_other_fields_changed(left: &Cell, right: &Cell) -> bool {
    let (Some(left_object), Some(right_object)) = (left.value.as_object(), right.value.as_object())
    else {
        return left.value != right.value;
    };
    let mut keys = BTreeSet::new();
    for object in [left_object, right_object] {
        keys.extend(
            object.keys().map(String::as_str).filter(|key| {
                !matches!(*key, "source" | "cell_type" | "outputs" | "execution_count")
            }),
        );
    }
    keys.into_iter()
        .any(|key| left_object.get(key) != right_object.get(key))
}

fn id_map(notebook: &Notebook) -> BTreeMap<String, Cell> {
    notebook
        .cells
        .iter()
        .filter_map(|cell| cell.id.clone().map(|id| (id, cell.clone())))
        .collect()
}

/// Expose a small helper for tests and callers that want to build a notebook
/// cell programmatically without depending on notebook-specific crates.
pub fn notebook_cell(id: &str, cell_type: &str, source: &str) -> Value {
    let mut object = Map::new();
    object.insert("id".to_string(), Value::String(id.to_string()));
    object.insert(
        "cell_type".to_string(),
        Value::String(cell_type.to_string()),
    );
    object.insert("metadata".to_string(), Value::Object(Map::new()));
    object.insert(
        "source".to_string(),
        Value::Array(
            source
                .split_inclusive('\n')
                .map(|line| Value::String(line.to_string()))
                .collect(),
        ),
    );
    if cell_type == "code" {
        object.insert("execution_count".to_string(), Value::Null);
        object.insert("outputs".to_string(), Value::Array(Vec::new()));
    }
    Value::Object(object)
}

pub fn notebook_json(cells: Vec<Value>) -> Value {
    json!({
        "cells": cells,
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5
    })
}

#[cfg(test)]
#[path = "../../tests/unit/diff/notebook.rs"]
mod tests;
