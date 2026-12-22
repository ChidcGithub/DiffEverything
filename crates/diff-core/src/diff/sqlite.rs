use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MAX_ROWS_PER_TABLE: usize = 10_000;

#[derive(Default)]
struct TableOptions {
    without_rowid: bool,
    strict: bool,
}

struct ColumnDetail {
    name: String,
    type_name: String,
    not_null: bool,
    default: Option<String>,
    primary_key: i64,
    hidden: String,
}

struct ForeignKeyRow {
    id: i64,
    seq: i64,
    table: String,
    from: String,
    to: Option<String>,
    on_update: String,
    on_delete: String,
    match_type: String,
}

pub fn parse_sqlite(bytes: &[u8]) -> Result<Value, String> {
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let path = dir.path().join("database.sqlite");
    std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
    let connection = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| error.to_string())?;

    let mut root = Map::new();
    root.insert(
        "schema".to_string(),
        Value::Array(read_schema(&connection)?),
    );

    let table_options = read_table_options(&connection)?;
    let mut tables = Map::new();
    for name in read_object_names(&connection, "table")? {
        tables.insert(
            name.clone(),
            read_table(&connection, &name, table_options.get(&name))?,
        );
    }
    root.insert("tables".to_string(), Value::Object(tables));

    let mut views = Map::new();
    for name in read_object_names(&connection, "view")? {
        views.insert(name.clone(), read_view(&connection, &name)?);
    }
    root.insert("views".to_string(), Value::Object(views));

    Ok(Value::Object(root))
}

fn read_object_names(connection: &Connection, object_type: &str) -> Result<Vec<String>, String> {
    let mut statement = connection
        .prepare(
            "SELECT name FROM sqlite_master \
             WHERE type = ?1 AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(rusqlite::params![object_type], |row| {
            row.get::<_, String>(0)
        })
        .map_err(|error| error.to_string())?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| error.to_string())
}

fn read_schema(connection: &Connection) -> Result<Vec<Value>, String> {
    let mut statement = connection
        .prepare(
            "SELECT type, name, tbl_name, COALESCE(sql, '') FROM sqlite_master \
             WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| {
            let sql = row.get::<_, String>(3)?;
            Ok(json!({
                "type": row.get::<_, String>(0)?,
                "name": row.get::<_, String>(1)?,
                "table": row.get::<_, String>(2)?,
                "sql": canonicalize_sql(&sql),
            }))
        })
        .map_err(|error| error.to_string())?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| error.to_string())
}

fn read_table(
    connection: &Connection,
    name: &str,
    options: Option<&TableOptions>,
) -> Result<Value, String> {
    let column_details = read_column_details(connection, name)?;
    let foreign_keys = read_foreign_keys(connection, name)?;
    let mut primary_key_columns: Vec<&ColumnDetail> = column_details
        .iter()
        .filter(|column| column.primary_key > 0)
        .collect();
    primary_key_columns.sort_by_key(|column| column.primary_key);
    let primary_key_names: Vec<String> = primary_key_columns
        .iter()
        .map(|column| column.name.clone())
        .collect();
    let (columns, rows, truncated) = read_rows(connection, name, &primary_key_names)?;
    let details: Vec<Value> = column_details
        .iter()
        .map(|column| {
            json!({
                "name": column.name.clone(),
                "type": column.type_name.clone(),
                "not_null": column.not_null,
                "default": column.default.clone(),
                "primary_key": column.primary_key,
                "hidden": column.hidden.clone(),
            })
        })
        .collect();

    Ok(json!({
        "columns": columns,
        "column_details": details,
        "foreign_keys": foreign_keys,
        "without_rowid": options.is_some_and(|options| options.without_rowid),
        "strict": options.is_some_and(|options| options.strict),
        "rows": rows,
        "truncated": truncated,
    }))
}

fn read_view(connection: &Connection, name: &str) -> Result<Value, String> {
    let (columns, rows, truncated) = read_rows(connection, name, &[])?;
    Ok(json!({
        "columns": columns,
        "rows": rows,
        "truncated": truncated,
    }))
}

fn read_column_details(connection: &Connection, name: &str) -> Result<Vec<ColumnDetail>, String> {
    let quoted = quote_identifier(name);
    let mut statement = connection
        .prepare(&format!("PRAGMA table_xinfo({quoted})"))
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| {
            let type_name = row.get::<_, String>(2)?;
            let default = row.get::<_, Option<String>>(4)?;
            Ok(ColumnDetail {
                name: row.get(1)?,
                type_name: canonicalize_sql(&type_name),
                not_null: row.get::<_, i64>(3)? != 0,
                default: default.map(|value| canonicalize_sql(&value)),
                primary_key: row.get(5)?,
                hidden: hidden_label(row.get(6)?).to_string(),
            })
        })
        .map_err(|error| error.to_string())?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| error.to_string())
}

fn hidden_label(hidden: i64) -> &'static str {
    match hidden {
        0 => "normal",
        1 => "hidden",
        2 => "generated_virtual",
        3 => "generated_stored",
        _ => "unknown",
    }
}

fn read_foreign_keys(connection: &Connection, name: &str) -> Result<Vec<Value>, String> {
    let quoted = quote_identifier(name);
    let mut statement = connection
        .prepare(&format!("PRAGMA foreign_key_list({quoted})"))
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok(ForeignKeyRow {
                id: row.get(0)?,
                seq: row.get(1)?,
                table: row.get(2)?,
                from: row.get(3)?,
                to: row.get(4)?,
                on_update: row.get(5)?,
                on_delete: row.get(6)?,
                match_type: row.get(7)?,
            })
        })
        .map_err(|error| error.to_string())?;
    let rows = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| error.to_string())?;

    let mut groups: BTreeMap<i64, Vec<ForeignKeyRow>> = BTreeMap::new();
    for row in rows {
        groups.entry(row.id).or_default().push(row);
    }
    let mut foreign_keys = Vec::new();
    for (_, mut group) in groups {
        group.sort_by_key(|row| row.seq);
        let first = &group[0];
        let columns: Vec<Value> = group
            .iter()
            .map(|row| Value::String(row.from.clone()))
            .collect();
        let referenced_columns: Vec<Value> = group
            .iter()
            .map(|row| row.to.clone().map_or(Value::Null, Value::String))
            .collect();
        foreign_keys.push(json!({
            "columns": columns,
            "references_table": first.table.clone(),
            "references_columns": referenced_columns,
            "on_update": first.on_update.clone(),
            "on_delete": first.on_delete.clone(),
            "match": first.match_type.clone(),
        }));
    }
    foreign_keys.sort_by_cached_key(|value| serde_json::to_string(value).unwrap_or_default());
    Ok(foreign_keys)
}

fn read_table_options(connection: &Connection) -> Result<BTreeMap<String, TableOptions>, String> {
    let mut options = BTreeMap::new();
    let mut statement = connection
        .prepare("PRAGMA main.table_list")
        .map_err(|error| error.to_string())?;
    let mut rows = statement.query([]).map_err(|error| error.to_string())?;
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        let schema: String = row.get(0).map_err(|error| error.to_string())?;
        let name: String = row.get(1).map_err(|error| error.to_string())?;
        let object_type: String = row.get(2).map_err(|error| error.to_string())?;
        if schema == "main" && object_type == "table" {
            let without_rowid: i64 = row.get(4).map_err(|error| error.to_string())?;
            let strict: i64 = row.get(5).map_err(|error| error.to_string())?;
            options.insert(
                name,
                TableOptions {
                    without_rowid: without_rowid != 0,
                    strict: strict != 0,
                },
            );
        }
    }
    Ok(options)
}

fn read_rows(
    connection: &Connection,
    name: &str,
    primary_key_columns: &[String],
) -> Result<(Vec<String>, Vec<Value>, bool), String> {
    let quoted = quote_identifier(name);
    let columns: Vec<String> = {
        let statement = connection
            .prepare(&format!("SELECT * FROM {quoted}"))
            .map_err(|error| error.to_string())?;
        statement
            .column_names()
            .iter()
            .map(|column| column.to_string())
            .collect()
    };

    let mut order = Vec::new();
    for primary_key in primary_key_columns {
        if let Some(index) = columns
            .iter()
            .position(|column| column.eq_ignore_ascii_case(primary_key))
        {
            let ordinal = index + 1;
            if !order.contains(&ordinal) {
                order.push(ordinal);
            }
        }
    }
    for index in 1..=columns.len() {
        if !order.contains(&index) {
            order.push(index);
        }
    }
    let order_clause = if order.is_empty() {
        String::new()
    } else {
        let ordinals: Vec<String> = order.iter().map(usize::to_string).collect();
        format!(" ORDER BY {}", ordinals.join(", "))
    };

    let mut statement = connection
        .prepare(&format!(
            "SELECT * FROM {quoted}{order_clause} LIMIT {}",
            MAX_ROWS_PER_TABLE + 1
        ))
        .map_err(|error| error.to_string())?;
    let column_count = columns.len();
    let mut rows = Vec::new();
    {
        let mut query = statement.query([]).map_err(|error| error.to_string())?;
        while let Some(row) = query.next().map_err(|error| error.to_string())? {
            let mut values = Vec::with_capacity(column_count);
            for index in 0..column_count {
                values.push(sql_value(row, index)?);
            }
            rows.push(Value::Array(values));
        }
    }
    let truncated = rows.len() > MAX_ROWS_PER_TABLE;
    if truncated {
        rows.truncate(MAX_ROWS_PER_TABLE);
    }
    Ok((columns, rows, truncated))
}

fn sql_value(row: &rusqlite::Row<'_>, index: usize) -> Result<Value, String> {
    Ok(
        match row.get_ref(index).map_err(|error| error.to_string())? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(value) => Value::from(value),
            ValueRef::Real(value) => {
                if value.is_finite() {
                    serde_json::Number::from_f64(value)
                        .map(Value::Number)
                        .unwrap_or(Value::Null)
                } else if value.is_nan() {
                    json!({ "$float": "nan" })
                } else if value.is_sign_negative() {
                    json!({ "$float": "-inf" })
                } else {
                    json!({ "$float": "inf" })
                }
            }
            ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
                Ok(text) => Value::String(text.to_string()),
                Err(_) => json!({
                    "$text_hex": bytes_to_hex(bytes),
                    "$size": bytes.len(),
                }),
            },
            ValueRef::Blob(bytes) => json!({
                "$blob_hex": bytes_to_hex(bytes),
                "$size": bytes.len(),
            }),
        },
    )
}

fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Canonicalize SQL DDL text so formatting, comments and keyword/identifier
/// case do not produce false differences. String literals and quoted
/// identifiers are preserved verbatim.
fn canonicalize_sql(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'-' && bytes.get(index + 1) == Some(&b'-') {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' && bytes[index] != b'\r' {
                index += 1;
            }
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                index += 1;
            }
            if index + 1 < bytes.len() {
                index += 2;
            } else {
                index = bytes.len();
            }
            continue;
        }
        if matches!(byte, b'\'' | b'"' | b'`') {
            let quote = byte;
            let start = index;
            index += 1;
            while index < bytes.len() {
                if bytes[index] == quote {
                    if bytes.get(index + 1) == Some(&quote) {
                        index += 2;
                        continue;
                    }
                    index += 1;
                    break;
                }
                index += 1;
            }
            tokens.push(sql[start..index].to_string());
            continue;
        }
        if byte == b'[' {
            let start = index;
            index += 1;
            while index < bytes.len() && bytes[index] != b']' {
                index += 1;
            }
            if index < bytes.len() {
                index += 1;
            }
            tokens.push(sql[start..index].to_string());
            continue;
        }
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80 {
            let start = index;
            while index < bytes.len() {
                let Some(character) = sql[index..].chars().next() else {
                    break;
                };
                if character.is_ascii_alphanumeric() || matches!(character, '_' | '$') {
                    index += 1;
                } else if !character.is_ascii() {
                    index += character.len_utf8();
                } else {
                    break;
                }
            }
            tokens.push(sql[start..index].to_ascii_uppercase());
            continue;
        }
        let Some(character) = sql[index..].chars().next() else {
            break;
        };
        tokens.push(character.to_string());
        index += character.len_utf8();
    }
    while tokens.last().is_some_and(|token| token == ";") {
        tokens.pop();
    }
    tokens.join(" ")
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
#[path = "../../tests/unit/diff/sqlite.rs"]
mod tests;
